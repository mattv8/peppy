//! Owner and vault-request enrollment steps for the hosted client.

use super::*;

impl EnrollmentClient {
    /// Confirms that protected pending first-owner state belongs to this canonical origin.
    pub fn is_pending_owner_creation_for_origin(&self, origin: &str) -> bool {
        self.mode == EnrollmentMode::Fresh
            && self.owner.is_some()
            && self.vault_request.is_none()
            && self.origin == origin
    }

    /// Checks a resumed first-owner passphrase against the checkpointed public vault header.
    pub fn owner_passphrase_matches(&self, passphrase: &str) -> Result<bool, HostedClientError> {
        let owner = self
            .owner
            .as_ref()
            .ok_or(HostedClientError::InvalidRequest)?;
        let passphrase = Zeroizing::new(passphrase.to_owned());
        let Ok(root) = derive_root_key(&passphrase, &owner.profile) else {
            return Ok(false);
        };
        Ok(verify_vault_check_header(&root, &owner.profile, &owner.header).is_ok())
    }

    pub fn create_owner_request(
        &mut self,
        setup_token: String,
        username: String,
        admin_password: String,
        passphrase: String,
    ) -> Result<String, HostedClientError> {
        if self.mode != EnrollmentMode::Fresh
            || admin_password.len() < 12
            || admin_password.len() > 1024
        {
            return Err(HostedClientError::InvalidRequest);
        }
        let passphrase = Zeroizing::new(passphrase);
        if !peppy_crypto::passphrase::passphrase_acceptable(&passphrase) {
            return Err(HostedClientError::InvalidRequest);
        }
        let root = self.prepare_owner_material(&passphrase)?;
        let owner = self.owner.as_ref().ok_or(HostedClientError::Crypto)?;
        let admission = derive_admission_keypair(&root).map_err(|_| HostedClientError::Crypto)?;
        let material = vault_material(&owner.profile, &owner.header, admission.public_key())?;
        let request = ClaimInstanceRequest {
            operation_id: owner.operation_id,
            setup_token,
            username,
            admin_password,
            device: self.device()?,
            material,
            credential_digest: credential_digest(&self.credential),
        };
        serde_json::to_string(&request).map_err(|_| HostedClientError::InvalidRequest)
    }

    /// Parses only canonical HTTPS web invite links accepted by the enrollment client.
    pub fn parse_vault_invite_link(link: &str) -> Result<VaultInvite, HostedClientError> {
        let url = url::Url::parse(link).map_err(|_| HostedClientError::InvalidRequest)?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.path() != "/"
        {
            return Err(HostedClientError::InvalidRequest);
        }
        let fragment = url.fragment().ok_or(HostedClientError::InvalidRequest)?;
        let invite_token = fragment
            .strip_prefix("invite=")
            .filter(|token| !token.contains('&'))
            .ok_or(HostedClientError::InvalidRequest)?
            .to_owned();
        decode_b64_32(&invite_token)?;
        let mut origin = url;
        origin.set_fragment(None);
        origin.set_path("");
        let origin = canonical_origin(origin.as_str())?;
        Ok(VaultInvite {
            origin,
            invite_token,
        })
    }

    /// Creates the requester-authenticated submission body once and reuses it until cleared.
    pub fn begin_vault_request(
        &mut self,
        origin: String,
        invite_token: String,
        display_name: String,
    ) -> Result<String, HostedClientError> {
        let invite_token = Zeroizing::new(invite_token);
        if self.mode != EnrollmentMode::Fresh || canonical_origin(&origin)? != self.origin {
            return Err(HostedClientError::InvalidRequest);
        }
        if let Some(request) = &self.vault_request {
            return self.submit_vault_request(request);
        }
        if display_name.is_empty()
            || display_name.len() > 64
            || display_name.chars().any(char::is_control)
        {
            return Err(HostedClientError::InvalidRequest);
        }
        decode_b64_32(&invite_token)?;
        let mut secret = [0_u8; 32];
        libsodium_rs::random::fill_bytes(&mut secret);
        self.vault_request = Some(VaultRequest {
            request_id: Uuid::new_v4(),
            invite_token,
            display_name,
            secret: Zeroizing::new(URL_SAFE_NO_PAD.encode(secret)),
            accepted: Cell::new(false),
        });
        secret.zeroize();
        self.submit_vault_request(
            self.vault_request
                .as_ref()
                .ok_or(HostedClientError::Crypto)?,
        )
    }

    pub fn accept_vault_request_created(
        &self,
        created_json: String,
    ) -> Result<(), HostedClientError> {
        let created: VaultRequestCreated = parse(&created_json)?;
        let request = self
            .vault_request
            .as_ref()
            .ok_or(HostedClientError::InvalidRequest)?;
        if created.request_id != request.request_id || created.expires_in_seconds == 0 {
            return Err(HostedClientError::InvalidRequest);
        }
        request.accepted.set(true);
        Ok(())
    }

    /// Returns the request secret for the `Peppy-Vault-Request` HTTP header.
    pub fn vault_request_header(&self) -> Result<String, HostedClientError> {
        Ok(self
            .vault_request
            .as_ref()
            .ok_or(HostedClientError::InvalidRequest)?
            .secret
            .to_string())
    }

    /// Returns whether the server has acknowledged this request, not whether it is approved.
    /// A matching status response also records acknowledgement, including terminal statuses.
    pub fn vault_request_accepted(&self) -> bool {
        self.vault_request
            .as_ref()
            .is_some_and(|request| request.accepted.get())
    }

    /// Returns whether locally prepared owner material is available for recovery.
    pub fn has_prepared_owner_material(&self) -> bool {
        self.owner.is_some()
    }

    /// Parses a matching status and records request acknowledgement regardless of its state.
    pub fn parse_vault_request_status(
        &self,
        status_json: String,
    ) -> Result<String, HostedClientError> {
        let status: VaultRequestStatus = parse(&status_json)?;
        let request = self
            .vault_request
            .as_ref()
            .ok_or(HostedClientError::InvalidRequest)?;
        if status.request_id != request.request_id {
            return Err(HostedClientError::InvalidRequest);
        }
        request.accepted.set(true);
        Ok(match status.state {
            VaultRequestState::Pending => "pending",
            VaultRequestState::Approved => "approved",
            VaultRequestState::Denied => "denied",
            VaultRequestState::Completed => "completed",
            VaultRequestState::Expired => "expired",
        }
        .into())
    }

    pub fn create_vault_request(
        &mut self,
        username: String,
        admin_password: String,
        passphrase: String,
    ) -> Result<String, HostedClientError> {
        if self.mode != EnrollmentMode::Fresh
            || admin_password.len() < 12
            || admin_password.len() > 1024
        {
            return Err(HostedClientError::InvalidRequest);
        }
        let username = normalize_username(&username)?;
        let (request_id, request_secret) = {
            let request = self
                .vault_request
                .as_ref()
                .ok_or(HostedClientError::InvalidRequest)?;
            if !request.accepted.get() {
                return Err(HostedClientError::InvalidRequest);
            }
            (request.request_id, request.secret.to_string())
        };
        let passphrase = Zeroizing::new(passphrase);
        if !peppy_crypto::passphrase::passphrase_acceptable(&passphrase) {
            return Err(HostedClientError::InvalidRequest);
        }
        let root = self.prepare_owner_material(&passphrase)?;
        let owner = self.owner.as_ref().ok_or(HostedClientError::Crypto)?;
        let admission = derive_admission_keypair(&root).map_err(|_| HostedClientError::Crypto)?;
        serde_json::to_string(&CreateVaultRequest {
            request_id,
            request_secret,
            operation_id: owner.operation_id,
            username,
            admin_password,
            device: self.device()?,
            material: vault_material(&owner.profile, &owner.header, admission.public_key())?,
            credential_digest: credential_digest(&self.credential),
        })
        .map_err(|_| HostedClientError::InvalidRequest)
    }

    pub fn clear_vault_request(&mut self) {
        self.vault_request = None;
        self.owner = None;
    }

    pub fn pending_vault_request(&self) -> Option<(String, String, String)> {
        self.vault_request.as_ref().map(|request| {
            (
                self.origin.clone(),
                request.request_id.to_string(),
                request.display_name.clone(),
            )
        })
    }

    pub(super) fn prepare_owner_material(
        &mut self,
        passphrase: &str,
    ) -> Result<RootKey, HostedClientError> {
        if self.owner.is_none() {
            let profile =
                KeyProfile::new(Uuid::new_v4(), 1).map_err(|_| HostedClientError::Crypto)?;
            let root =
                derive_root_key(passphrase, &profile).map_err(|_| HostedClientError::Crypto)?;
            let header = create_vault_check_header(&root, profile.clone())
                .map_err(|_| HostedClientError::Crypto)?;
            self.owner = Some(OwnerMaterial {
                operation_id: Uuid::new_v4(),
                profile,
                header,
            });
            return Ok(root);
        }
        let owner = self.owner.as_ref().ok_or(HostedClientError::Crypto)?;
        let root =
            derive_root_key(passphrase, &owner.profile).map_err(|_| HostedClientError::Crypto)?;
        verify_vault_check_header(&root, &owner.profile, &owner.header)
            .map_err(|_| HostedClientError::InvalidRequest)?;
        Ok(root)
    }

    pub(super) fn submit_vault_request(
        &self,
        request: &VaultRequest,
    ) -> Result<String, HostedClientError> {
        let mut submission = SubmitVaultRequest {
            request_id: request.request_id,
            invite_token: request.invite_token.to_string(),
            display_name: request.display_name.clone(),
            client: self.kind,
            request_secret_digest: lowercase_hex(&Sha256::digest(request.secret.as_bytes())),
        };
        let result =
            serde_json::to_string(&submission).map_err(|_| HostedClientError::InvalidRequest);
        submission.invite_token.zeroize();
        result
    }

    /// Finalizes the first owner only when the claimed ids still match this checkpointed owner.
    pub fn finish_owner_admission(
        &self,
        response_json: String,
        passphrase: String,
    ) -> Result<NativeEnrollmentIdentity, HostedClientError> {
        let passphrase = Zeroizing::new(passphrase);
        let response: ClaimInstanceResponse = parse(&response_json)?;
        if self.mode != EnrollmentMode::Fresh {
            return Err(HostedClientError::InvalidRequest);
        }
        let owner = self
            .owner
            .as_ref()
            .ok_or(HostedClientError::InvalidRequest)?;
        if response.vault_id != owner.profile.vault_id || response.device_id != self.device_id {
            return Err(HostedClientError::InvalidRequest);
        }
        self.identity_from_profile(
            response.vault_id,
            EnrollmentRole::Owner,
            owner.profile.clone(),
            owner.header.clone(),
            &passphrase,
        )
    }
}
