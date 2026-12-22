use super::*;

const ORIGIN: &str = "https://enroll.example";
const SECRET: &str = "alpha bravo charlie delta echo foxtrot";

#[test]
fn owner_promotion_proof_and_input_validation() {
    use peppy_crypto::enrollment::verify_admission_signature;
    use peppy_hosted_api::enrollment::PromoteOwnerRequest;
    let vault_id = Uuid::new_v4();
    let device_id = Uuid::new_v4();
    let profile = KeyProfile::new(vault_id, 1).unwrap();
    let root = derive_root_key(SECRET, &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let token = "ab".repeat(48);
    let build = |origin, profile: &KeyProfile, header: &VaultCheckHeader, token: &str, secret| {
        promote_owner_request(origin, vault_id, device_id, profile, header, token, secret)
    };
    let request: PromoteOwnerRequest =
        serde_json::from_str(&build(ORIGIN, &profile, &header, &token, SECRET).unwrap()).unwrap();
    let mut context = EnrollmentContext {
        purpose: EnrollmentPurpose::OwnerPromotion,
        canonical_origin: ORIGIN.into(),
        vault_id,
        fingerprint: decode_hex32(&profile.fingerprint().unwrap()).unwrap(),
        key_epoch: profile.key_epoch,
        enrollment_id: Uuid::nil(),
        server_nonce: [0; 32],
        owner_transfer_public_key: [0; 32],
        recipient_transfer_public_key: [0; 32],
        recipient_signing_public_key: [0; 32],
        device_id,
        credential_digest: Sha256::digest(token.as_bytes()).into(),
        role: CryptoRole::Owner,
    };
    let signature: [u8; 64] = URL_SAFE_NO_PAD
        .decode(request.admission_signature)
        .unwrap()
        .try_into()
        .unwrap();
    let public = derive_admission_keypair(&root).unwrap().public_key();
    assert!(verify_admission_signature(&public, &context, &signature).unwrap());
    context.purpose = EnrollmentPurpose::Manual;
    assert!(!verify_admission_signature(&public, &context, &signature).unwrap());
    context.purpose = EnrollmentPurpose::OwnerPromotion;
    context.device_id = Uuid::new_v4();
    assert!(!verify_admission_signature(&public, &context, &signature).unwrap());
    context.device_id = device_id;
    context.credential_digest = Sha256::digest(b"other").into();
    assert!(!verify_admission_signature(&public, &context, &signature).unwrap());
    assert_eq!(
        build(ORIGIN, &profile, &header, &token, "wrong"),
        Err(OwnerPromotionError::WrongPassphrase)
    );
    assert_eq!(
        build("http://bad", &profile, &header, &token, SECRET),
        Err(OwnerPromotionError::InvalidRequest)
    );
    assert_eq!(
        build(ORIGIN, &profile, &header, "bad", SECRET),
        Err(OwnerPromotionError::InvalidRequest)
    );
    assert_eq!(
        build(ORIGIN, &profile, &header, &token, " wrong "),
        Err(OwnerPromotionError::WrongPassphrase)
    );
    assert_eq!(
        promote_owner_request(
            ORIGIN,
            Uuid::nil(),
            device_id,
            &profile,
            &header,
            &token,
            SECRET
        ),
        Err(OwnerPromotionError::InvalidRequest)
    );
    assert_eq!(
        promote_owner_request(
            ORIGIN,
            vault_id,
            Uuid::nil(),
            &profile,
            &header,
            &token,
            SECRET
        ),
        Err(OwnerPromotionError::InvalidRequest)
    );
    let other = KeyProfile::new(vault_id, 1).unwrap();
    assert_eq!(
        build(ORIGIN, &other, &header, &token, SECRET),
        Err(OwnerPromotionError::InvalidProfile)
    );
}

#[test]
fn owner_promotion_response_is_bound_to_owner_and_identity() {
    use peppy_hosted_api::enrollment::PromoteOwnerResponse;
    let vault_id = Uuid::new_v4();
    let device_id = Uuid::new_v4();
    let mut response = PromoteOwnerResponse {
        vault_id,
        device_id,
        role: EnrollmentRole::Owner,
        already_owner: false,
    };
    for already_owner in [false, true] {
        response.already_owner = already_owner;
        let json = serde_json::to_string(&response).unwrap();
        assert_eq!(
            verify_promote_owner_response(&json, vault_id, device_id).unwrap(),
            response
        );
        assert_eq!(
            verify_promote_owner_response(&json, Uuid::new_v4(), device_id),
            Err(OwnerPromotionError::InvalidRequest)
        );
        assert_eq!(
            verify_promote_owner_response(&json, vault_id, Uuid::new_v4()),
            Err(OwnerPromotionError::InvalidRequest)
        );
    }
    response.role = EnrollmentRole::Device;
    assert_eq!(
        verify_promote_owner_response(
            &serde_json::to_string(&response).unwrap(),
            vault_id,
            device_id
        ),
        Err(OwnerPromotionError::InvalidRequest)
    );
}

fn temporary_database_path(name: &str) -> std::path::PathBuf {
    let directory =
        std::env::temp_dir().join(format!("peppy-hosted-client-{name}-{}", Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    directory.join("owner.db")
}

fn phone_claimed_roundtrip() -> (
    EnrollmentClient,
    EnrollmentClient,
    InvitationStatus,
    VaultMaterial,
) {
    phone_claimed_roundtrip_with(EnrollmentMethod::Transfer)
}

fn phone_claimed_roundtrip_with(
    method: EnrollmentMethod,
) -> (
    EnrollmentClient,
    EnrollmentClient,
    InvitationStatus,
    VaultMaterial,
) {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    let owner_request: ClaimInstanceRequest = parse(
        &owner
            .create_owner_request(
                "setup".into(),
                "admin".into(),
                "password long enough".into(),
                SECRET.into(),
            )
            .unwrap(),
    )
    .unwrap();
    let invitation: CreateInvitationRequest =
        parse(&owner.create_phone_invitation(method).unwrap()).unwrap();
    owner
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id: Uuid::from_u128(7),
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    let qr: PhonePairingQr = parse(&owner.get_qr_payload().unwrap()).unwrap();
    let mut recipient =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Android, "phone".into()).unwrap();
    let claim_request: ClaimInvitationRequest = parse(
        &recipient
            .claim_phone_invitation(serde_json::to_string(&qr).unwrap())
            .unwrap(),
    )
    .unwrap();
    // The claim response carries the vault id, obtained from the locally generated profile.
    let profile: KeyProfile =
        serde_json::from_value(owner_request.material.profile.clone()).unwrap();
    recipient
        .consume_claim_response(
            serde_json::to_string(&InvitationClaim {
                invitation_id: Uuid::from_u128(7),
                claim_secret: URL_SAFE_NO_PAD.encode([4; 32]),
                origin: ORIGIN.into(),
                vault_id: profile.vault_id,
                fingerprint: owner_request.material.fingerprint.clone(),
                key_epoch: 1,
                method,
                owner_transfer_public_key: invitation.transfer_public_key.clone(),
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    let transcript = EnrollmentTranscript {
        origin: ORIGIN.into(),
        vault_id: profile.vault_id,
        fingerprint: owner_request.material.fingerprint.clone(),
        key_epoch: 1,
        enrollment_id: Uuid::from_u128(7),
        nonce: claim_request.invitation_token_digest.clone(),
        owner_transfer_public_key: invitation.transfer_public_key,
        recipient_transfer_public_key: claim_request.transfer_public_key,
        signing_public_key: claim_request.device.signing_public_key.clone(),
        device_id: claim_request.device.device_id,
        credential_digest: claim_request.credential_digest.clone(),
        role: EnrollmentRole::Gateway,
    };
    let claimed = InvitationStatus {
        state: EnrollmentState::Claimed,
        expires_in_seconds: 300,
        claim: Some(peppy_hosted_api::enrollment::InvitationPublicClaim {
            device: claim_request.device,
            transfer_public_key: transcript.recipient_transfer_public_key.clone(),
            credential_digest: transcript.credential_digest.clone(),
            claim_authenticator: claim_request.claim_authenticator,
        }),
        transcript: Some(transcript),
        encrypted_key_package: None,
        transfer_nonce: None,
        profile: None,
    };
    (owner, recipient, claimed, owner_request.material)
}

fn phone_roundtrip() -> (EnrollmentClient, InvitationStatus, VaultMaterial) {
    phone_roundtrip_with(EnrollmentMethod::Transfer)
}

fn phone_roundtrip_with(
    method: EnrollmentMethod,
) -> (EnrollmentClient, InvitationStatus, VaultMaterial) {
    let (owner, recipient, claimed, material) = phone_claimed_roundtrip_with(method);
    let mut spoofed = claimed.clone();
    spoofed.claim.as_mut().unwrap().credential_digest = "0".repeat(64);
    assert!(
        owner
            .approve_phone_invitation(serde_json::to_string(&spoofed).unwrap(), SECRET.into())
            .is_err()
    );
    let approval: ApproveInvitationRequest = parse(
        &owner
            .approve_phone_invitation(serde_json::to_string(&claimed).unwrap(), SECRET.into())
            .unwrap(),
    )
    .unwrap();
    let approved = InvitationStatus {
        state: EnrollmentState::Approved,
        encrypted_key_package: approval.encrypted_key_package,
        transfer_nonce: approval.transfer_nonce,
        profile: Some(material.profile.clone()),
        ..claimed
    };
    (recipient, approved, material)
}

#[test]
fn confirmed_owner_cancellation_allows_a_new_phone_invitation() {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    owner
        .create_owner_request(
            "setup".into(),
            "admin".into(),
            "password long enough".into(),
            SECRET.into(),
        )
        .unwrap();
    let invitation_id = Uuid::from_u128(7);
    owner
        .create_phone_invitation(EnrollmentMethod::Transfer)
        .unwrap();
    owner
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id,
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();

    owner
        .clear_cancelled_owner_invitation(invitation_id)
        .unwrap();

    owner
        .create_phone_invitation(EnrollmentMethod::Transfer)
        .unwrap();
    owner
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id: Uuid::from_u128(8),
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    assert!(owner.get_qr_payload().is_ok());
}

#[test]
fn cancelled_owner_invitation_rejects_a_different_id_without_losing_its_qr() {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    owner
        .create_owner_request(
            "setup".into(),
            "admin".into(),
            "password long enough".into(),
            SECRET.into(),
        )
        .unwrap();
    owner
        .create_phone_invitation(EnrollmentMethod::Transfer)
        .unwrap();
    owner
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id: Uuid::from_u128(7),
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    let qr = owner.get_qr_payload().unwrap();

    assert!(
        owner
            .clear_cancelled_owner_invitation(Uuid::from_u128(8))
            .is_err()
    );
    assert_eq!(owner.get_qr_payload().unwrap(), qr);
}

#[test]
fn cancelled_owner_draft_is_rejected_without_losing_its_keys() {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    owner
        .create_owner_request(
            "setup".into(),
            "admin".into(),
            "password long enough".into(),
            SECRET.into(),
        )
        .unwrap();
    owner
        .create_phone_invitation(EnrollmentMethod::Transfer)
        .unwrap();

    assert!(
        owner
            .clear_cancelled_owner_invitation(Uuid::from_u128(7))
            .is_err()
    );
    owner
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id: Uuid::from_u128(7),
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    assert!(owner.get_qr_payload().is_ok());
}

#[test]
fn cancelling_without_a_phone_flow_is_idempotent() {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    owner
        .create_owner_request(
            "setup".into(),
            "admin".into(),
            "password long enough".into(),
            SECRET.into(),
        )
        .unwrap();

    owner
        .clear_cancelled_owner_invitation(Uuid::from_u128(7))
        .unwrap();
    owner
        .clear_cancelled_owner_invitation(Uuid::from_u128(7))
        .unwrap();
}

#[test]
fn owner_phone_view_exposes_and_validates_the_active_invitation() {
    let (owner, _recipient, claimed, _material) = phone_claimed_roundtrip();
    assert_eq!(owner.owner_invitation_id(), Some(Uuid::from_u128(7)));
    assert_eq!(owner.owner_phone_method(), Some(EnrollmentMethod::Transfer));

    let view = owner
        .owner_phone_view(serde_json::to_string(&claimed).unwrap())
        .unwrap();
    assert_eq!(view.invitation_id, Uuid::from_u128(7));
    assert_eq!(view.state, EnrollmentState::Claimed);
    assert_eq!(view.sas.unwrap().len(), 6);
    assert!(view.claim_digest.is_some());

    let mut foreign = claimed;
    foreign.transcript.as_mut().unwrap().enrollment_id = Uuid::new_v4();
    assert!(
        owner
            .owner_phone_view(serde_json::to_string(&foreign).unwrap())
            .is_err()
    );
    let claimless_approved = InvitationStatus {
        state: EnrollmentState::Approved,
        expires_in_seconds: 300,
        claim: None,
        transcript: None,
        encrypted_key_package: None,
        transfer_nonce: None,
        profile: None,
    };
    assert!(
        owner
            .owner_phone_view(serde_json::to_string(&claimless_approved).unwrap())
            .is_err()
    );
}

#[test]
fn owner_phone_view_claim_digest_is_canonical_and_changes_with_the_claim() {
    let (owner, _recipient, claimed, _material) = phone_claimed_roundtrip();
    let status_json = serde_json::to_string(&claimed).unwrap();
    let first = owner.owner_phone_view(status_json.clone()).unwrap();
    let second = owner.owner_phone_view(status_json).unwrap();
    assert_eq!(first.claim_digest, second.claim_digest);

    let mut changed_transcript = claimed;
    changed_transcript.transcript.as_mut().unwrap().key_epoch += 1;
    assert_ne!(
        first.claim_digest.unwrap(),
        owner
            .owner_phone_view(serde_json::to_string(&changed_transcript).unwrap())
            .unwrap()
            .claim_digest
            .unwrap()
    );
}

#[test]
fn owner_phone_view_digest_changes_for_a_second_valid_recipient_claim() {
    let (owner, _recipient, claimed, _material) = phone_claimed_roundtrip();
    let first = owner
        .owner_phone_view(serde_json::to_string(&claimed).unwrap())
        .unwrap();
    let qr: PhonePairingQr = parse(&owner.get_qr_payload().unwrap()).unwrap();
    let mut second_recipient =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Android, "second phone".into()).unwrap();
    let second_claim: ClaimInvitationRequest = parse(
        &second_recipient
            .claim_phone_invitation(serde_json::to_string(&qr).unwrap())
            .unwrap(),
    )
    .unwrap();
    let mut second_status = claimed;
    let transcript = second_status.transcript.as_mut().unwrap();
    transcript.recipient_transfer_public_key = second_claim.transfer_public_key.clone();
    transcript.signing_public_key = second_claim.device.signing_public_key.clone();
    transcript.device_id = second_claim.device.device_id;
    transcript.credential_digest = second_claim.credential_digest.clone();
    second_status.claim = Some(peppy_hosted_api::enrollment::InvitationPublicClaim {
        device: second_claim.device,
        transfer_public_key: second_claim.transfer_public_key,
        credential_digest: second_claim.credential_digest,
        claim_authenticator: second_claim.claim_authenticator,
    });
    let second = owner
        .owner_phone_view(serde_json::to_string(&second_status).unwrap())
        .unwrap();
    assert_ne!(first.claim_digest, second.claim_digest);
}

#[test]
fn phone_transfer_roundtrip_rejects_tampering_and_finishes_only_matching_metadata() {
    let (mut recipient, approved, material) = phone_roundtrip();
    let sas = recipient
        .phone_sas(serde_json::to_string(&approved).unwrap())
        .unwrap();
    assert_eq!(sas.len(), 6);
    let mut tampered = serde_json::to_value(&approved).unwrap();
    tampered["transcript"]["role"] = serde_json::json!("device");
    assert!(
        recipient
            .confirm_phone_invitation(tampered.to_string(), None)
            .is_err()
    );
    let mut incomplete = approved.clone();
    incomplete.encrypted_key_package = None;
    incomplete.transfer_nonce = None;
    assert!(
        recipient
            .confirm_phone_invitation(serde_json::to_string(&incomplete).unwrap(), None)
            .is_err()
    );
    let confirm = recipient
        .confirm_phone_invitation(serde_json::to_string(&approved).unwrap(), None)
        .unwrap();
    assert!(confirm.contains("admission_signature"));
    let transcript = approved.transcript.as_ref().unwrap();
    let wrong = AdmissionComplete {
        vault_id: transcript.vault_id,
        device_id: Uuid::new_v4(),
        role: EnrollmentRole::Gateway,
        material: material.clone(),
    };
    assert!(
        recipient
            .finish_phone_admission(serde_json::to_string(&wrong).unwrap())
            .is_err()
    );
}

#[test]
fn phone_confirmation_replays_the_exact_pending_request_after_ambiguous_loss() {
    let (mut recipient, approved, _material) = phone_roundtrip();
    let mut wrong_digest = approved.clone();
    wrong_digest.transcript.as_mut().unwrap().nonce = URL_SAFE_NO_PAD.encode([9; 32]);
    assert!(
        recipient
            .confirm_phone_invitation(serde_json::to_string(&wrong_digest).unwrap(), None)
            .is_err()
    );
    let approved = serde_json::to_string(&approved).unwrap();

    let request = recipient
        .confirm_phone_invitation(approved.clone(), None)
        .unwrap();
    assert_eq!(
        recipient.confirm_phone_invitation(approved, None).unwrap(),
        request
    );
    assert!(recipient.phone_status_request().is_ok());
}

#[test]
fn checkpoint_version_probe_rejects_duplicates_and_restores_v2() {
    let client = EnrollmentClient::new(ORIGIN.into(), ClientKind::Android, "phone".into()).unwrap();
    let checkpoint = client.checkpoint().unwrap();
    assert!(EnrollmentClient::restore(checkpoint.clone()).is_ok());
    let mut value: serde_json::Value = serde_json::from_slice(&checkpoint).unwrap();
    value["version"] = serde_json::json!(2);
    value.as_object_mut().unwrap().remove("vault_request");
    let restored = EnrollmentClient::restore(serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(restored.pending_vault_request().is_none());
    value["version"] = serde_json::json!(99);
    assert!(EnrollmentClient::restore(serde_json::to_vec(&value).unwrap()).is_err());
    assert!(EnrollmentClient::restore(br#"{"version":2,"version":3}"#.to_vec()).is_err());
    assert!(EnrollmentClient::restore(b"{".to_vec()).is_err());
}

#[test]
fn prepared_owner_root_matches_independent_derivation_and_resume() {
    let mut client =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Android, "phone".into()).unwrap();
    let root = client.prepare_owner_material(SECRET).unwrap();
    let profile = client.owner.as_ref().unwrap().profile.clone();
    let expected = derive_root_key(SECRET, &profile).unwrap();
    let public_key = derive_admission_keypair(&expected).unwrap().public_key();
    assert_eq!(
        derive_admission_keypair(&root).unwrap().public_key(),
        public_key
    );
    let mut restored = EnrollmentClient::restore(client.checkpoint().unwrap()).unwrap();
    let resumed = restored.prepare_owner_material(SECRET).unwrap();
    assert_eq!(
        derive_admission_keypair(&resumed).unwrap().public_key(),
        public_key
    );
    assert!(restored.prepare_owner_material("wrong phrase").is_err());
}

#[test]
fn phone_confirmation_allows_a_corrected_shared_secret_after_rejection() {
    let (mut recipient, approved, material) = phone_roundtrip_with(EnrollmentMethod::SharedSecret);
    let transcript = approved.transcript.as_ref().unwrap();
    let vault_id = transcript.vault_id;
    let device_id = transcript.device_id;
    let approved_json = serde_json::to_string(&approved).unwrap();

    let rejected_request = recipient
        .confirm_phone_invitation(approved_json.clone(), Some("wrong phrase".into()))
        .unwrap();
    let status_request = recipient.phone_status_request().unwrap();

    let mut missing_profile = approved.clone();
    missing_profile.profile = None;
    assert!(
        recipient
            .confirm_phone_invitation(
                serde_json::to_string(&missing_profile).unwrap(),
                Some(SECRET.into())
            )
            .is_err()
    );
    assert_eq!(recipient.phone_status_request().unwrap(), status_request);
    assert_eq!(
        recipient
            .confirm_phone_invitation(approved_json.clone(), None)
            .unwrap(),
        rejected_request
    );

    let mut malformed_profile = approved.clone();
    malformed_profile.profile = Some(serde_json::json!("not a profile"));
    assert!(
        recipient
            .confirm_phone_invitation(
                serde_json::to_string(&malformed_profile).unwrap(),
                Some(SECRET.into())
            )
            .is_err()
    );
    assert_eq!(recipient.phone_status_request().unwrap(), status_request);
    assert_eq!(
        recipient
            .confirm_phone_invitation(approved_json.clone(), None)
            .unwrap(),
        rejected_request
    );

    let corrected_request = recipient
        .confirm_phone_invitation(approved_json, Some(SECRET.into()))
        .unwrap();
    assert_ne!(corrected_request, rejected_request);

    let complete = AdmissionComplete {
        vault_id,
        device_id,
        role: EnrollmentRole::Gateway,
        material,
    };
    let complete = serde_json::to_string(&complete).unwrap();
    assert!(recipient.finish_phone_admission(complete.clone()).is_ok());
    assert!(recipient.finish_phone_admission(complete).is_err());
}

#[test]
fn phone_finish_rejects_same_profile_wrong_root_header_without_consuming_handoff() {
    let (mut recipient, approved, material) = phone_roundtrip();
    recipient
        .confirm_phone_invitation(serde_json::to_string(&approved).unwrap(), None)
        .unwrap();
    let transcript = approved.transcript.as_ref().unwrap();
    let profile: KeyProfile = serde_json::from_value(material.profile.clone()).unwrap();
    let attacker_root = derive_root_key("attacker phrase", &profile).unwrap();
    let attacker_header = create_vault_check_header(&attacker_root, profile.clone()).unwrap();
    let wrong = AdmissionComplete {
        vault_id: transcript.vault_id,
        device_id: transcript.device_id,
        role: EnrollmentRole::Gateway,
        material: vault_material(&profile, &attacker_header, [0; 32]).unwrap(),
    };
    assert!(
        recipient
            .finish_phone_admission(serde_json::to_string(&wrong).unwrap())
            .is_err()
    );

    let correct = AdmissionComplete {
        vault_id: transcript.vault_id,
        device_id: transcript.device_id,
        role: EnrollmentRole::Gateway,
        material,
    };
    assert!(
        recipient
            .finish_phone_admission(serde_json::to_string(&correct).unwrap())
            .is_ok()
    );
}

#[test]
fn shared_secret_finish_rejects_wrong_header_without_consuming_confirmation() {
    let (mut recipient, approved, material) = phone_roundtrip_with(EnrollmentMethod::SharedSecret);
    let approved_json = serde_json::to_string(&approved).unwrap();
    let request = recipient
        .confirm_phone_invitation(approved_json.clone(), Some(SECRET.into()))
        .unwrap();
    let transcript = approved.transcript.as_ref().unwrap();
    let profile: KeyProfile = serde_json::from_value(material.profile.clone()).unwrap();
    let attacker_root = derive_root_key("attacker phrase", &profile).unwrap();
    let attacker_header = create_vault_check_header(&attacker_root, profile.clone()).unwrap();
    let wrong = AdmissionComplete {
        vault_id: transcript.vault_id,
        device_id: transcript.device_id,
        role: EnrollmentRole::Gateway,
        material: vault_material(&profile, &attacker_header, [0; 32]).unwrap(),
    };
    assert!(
        recipient
            .finish_phone_admission(serde_json::to_string(&wrong).unwrap())
            .is_err()
    );
    assert_eq!(
        recipient
            .confirm_phone_invitation(approved_json, None)
            .unwrap(),
        request
    );
    let correct = AdmissionComplete {
        vault_id: transcript.vault_id,
        device_id: transcript.device_id,
        role: EnrollmentRole::Gateway,
        material,
    };
    let correct = serde_json::to_string(&correct).unwrap();
    assert!(recipient.finish_phone_admission(correct.clone()).is_ok());
    assert!(recipient.finish_phone_admission(correct).is_err());
}

#[test]
fn owner_rejects_a_consistent_relay_claim_before_sas_or_handoff() {
    let (owner, _recipient, claimed, _material) = phone_claimed_roundtrip();
    let honest_status = serde_json::to_string(&claimed).unwrap();
    let mut relayed = claimed;
    let captured_authenticator = relayed.claim.as_ref().unwrap().claim_authenticator.clone();
    let relay_recipient_key =
        URL_SAFE_NO_PAD.encode(TransferKeypair::generate().unwrap().public_key());
    relayed.claim.as_mut().unwrap().transfer_public_key = relay_recipient_key.clone();
    relayed
        .transcript
        .as_mut()
        .unwrap()
        .recipient_transfer_public_key = relay_recipient_key;

    assert_eq!(
        relayed.claim.as_ref().unwrap().transfer_public_key,
        relayed
            .transcript
            .as_ref()
            .unwrap()
            .recipient_transfer_public_key
    );
    assert_eq!(
        relayed.claim.as_ref().unwrap().claim_authenticator,
        captured_authenticator
    );
    let relayed_status = serde_json::to_string(&relayed).unwrap();
    assert!(owner.phone_sas(relayed_status.clone()).is_err());
    assert!(
        owner
            .approve_phone_invitation(relayed_status, SECRET.into())
            .is_err()
    );
    assert_eq!(owner.phone_sas(honest_status.clone()).unwrap().len(), 6);
    assert!(
        owner
            .approve_phone_invitation(honest_status, SECRET.into())
            .is_ok()
    );
}

#[test]
fn client_approval_seals_a_verified_transfer_without_a_passphrase() {
    let (owner, mut recipient, claimed, material) = phone_claimed_roundtrip();
    let profile: KeyProfile = serde_json::from_value(material.profile.clone()).unwrap();
    let header: VaultCheckHeader =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(material.check_header).unwrap()).unwrap();
    let database_path = temporary_database_path("transfer");
    let client = peppy_client_core::Client::open(
        peppy_client_core::ClientConfig {
            database_path: database_path.clone(),
            vault_id: peppy_client_core::VaultId(profile.vault_id),
            device_id: peppy_client_core::DeviceId::new(),
        },
        peppy_client_core::DatabaseKey::new(&[9; 32]).unwrap(),
    )
    .unwrap();
    client.unlock(&profile, &header, SECRET).unwrap();

    let approval: ApproveInvitationRequest = parse(
        &owner
            .approve_phone_invitation_with_client(serde_json::to_string(&claimed).unwrap(), &client)
            .unwrap(),
    )
    .unwrap();
    assert!(approval.encrypted_key_package.is_some());
    assert!(approval.transfer_nonce.is_some());
    let approved = InvitationStatus {
        state: EnrollmentState::Approved,
        encrypted_key_package: approval.encrypted_key_package,
        transfer_nonce: approval.transfer_nonce,
        profile: Some(material.profile),
        ..claimed
    };
    assert!(
        recipient
            .confirm_phone_invitation(serde_json::to_string(&approved).unwrap(), None)
            .is_ok()
    );
    drop(client);
    std::fs::remove_dir_all(database_path.parent().unwrap()).unwrap();
}

#[test]
fn client_approval_distinguishes_unavailable_capability_from_profile_mismatch() {
    let (owner, _recipient, claimed, material) = phone_claimed_roundtrip();
    let profile: KeyProfile = serde_json::from_value(material.profile.clone()).unwrap();
    let header: VaultCheckHeader =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(material.check_header).unwrap()).unwrap();
    let database_path = temporary_database_path("error-contract");
    let config = peppy_client_core::ClientConfig {
        database_path: database_path.clone(),
        vault_id: peppy_client_core::VaultId(profile.vault_id),
        device_id: peppy_client_core::DeviceId::new(),
    };
    let source = peppy_client_core::Client::open(
        config.clone(),
        peppy_client_core::DatabaseKey::new(&[11; 32]).unwrap(),
    )
    .unwrap();
    source.unlock(&profile, &header, SECRET).unwrap();
    let cache = source.export_native_key_cache(profile.key_epoch).unwrap();
    drop(source);
    let cache_only = peppy_client_core::Client::open(
        config,
        peppy_client_core::DatabaseKey::new(&[11; 32]).unwrap(),
    )
    .unwrap();
    cache_only.import_native_key_cache(&cache).unwrap();
    assert!(matches!(
        owner.approve_phone_invitation_with_client(
            serde_json::to_string(&claimed).unwrap(),
            &cache_only,
        ),
        Err(HostedClientError::KeysUnavailable)
    ));

    let active_database_path = temporary_database_path("profile-mismatch");
    let active = peppy_client_core::Client::open(
        peppy_client_core::ClientConfig {
            database_path: active_database_path.clone(),
            vault_id: peppy_client_core::VaultId(profile.vault_id),
            device_id: peppy_client_core::DeviceId::new(),
        },
        peppy_client_core::DatabaseKey::new(&[12; 32]).unwrap(),
    )
    .unwrap();
    active.unlock(&profile, &header, SECRET).unwrap();
    let mut bad_epoch = claimed;
    bad_epoch.transcript.as_mut().unwrap().key_epoch += 1;
    assert!(matches!(
        owner.approve_phone_invitation_with_client(
            serde_json::to_string(&bad_epoch).unwrap(),
            &active,
        ),
        Err(HostedClientError::InvalidProfile)
    ));
    drop(cache_only);
    drop(active);
    std::fs::remove_dir_all(database_path.parent().unwrap()).unwrap();
    std::fs::remove_dir_all(active_database_path.parent().unwrap()).unwrap();
}

#[test]
fn client_approval_keeps_shared_secret_mode_root_free() {
    let (owner, _recipient, claimed, material) =
        phone_claimed_roundtrip_with(EnrollmentMethod::SharedSecret);
    let profile: KeyProfile = serde_json::from_value(material.profile).unwrap();
    let database_path = temporary_database_path("shared-secret");
    let client = peppy_client_core::Client::open(
        peppy_client_core::ClientConfig {
            database_path: database_path.clone(),
            vault_id: peppy_client_core::VaultId(profile.vault_id),
            device_id: peppy_client_core::DeviceId::new(),
        },
        peppy_client_core::DatabaseKey::new(&[10; 32]).unwrap(),
    )
    .unwrap();

    let approval: ApproveInvitationRequest = parse(
        &owner
            .approve_phone_invitation_with_client(serde_json::to_string(&claimed).unwrap(), &client)
            .unwrap(),
    )
    .unwrap();
    assert!(approval.encrypted_key_package.is_none());
    assert!(approval.transfer_nonce.is_none());
    drop(client);
    std::fs::remove_dir_all(database_path.parent().unwrap()).unwrap();
}

#[test]
fn recipient_rejects_a_relay_owner_key_before_sas_or_admission() {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    let owner_request: ClaimInstanceRequest = parse(
        &owner
            .create_owner_request(
                "setup".into(),
                "admin".into(),
                "password long enough".into(),
                SECRET.into(),
            )
            .unwrap(),
    )
    .unwrap();
    let invitation: CreateInvitationRequest = parse(
        &owner
            .create_phone_invitation(EnrollmentMethod::Transfer)
            .unwrap(),
    )
    .unwrap();
    owner
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id: Uuid::from_u128(7),
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    let qr: PhonePairingQr = parse(&owner.get_qr_payload().unwrap()).unwrap();
    let mut recipient =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Android, "phone".into()).unwrap();
    let claim_request: ClaimInvitationRequest = parse(
        &recipient
            .claim_phone_invitation(serde_json::to_string(&qr).unwrap())
            .unwrap(),
    )
    .unwrap();
    let profile: KeyProfile =
        serde_json::from_value(owner_request.material.profile.clone()).unwrap();
    let relay_owner_key = URL_SAFE_NO_PAD.encode(TransferKeypair::generate().unwrap().public_key());
    let relay_claim = InvitationClaim {
        invitation_id: Uuid::from_u128(7),
        claim_secret: URL_SAFE_NO_PAD.encode([4; 32]),
        origin: ORIGIN.into(),
        vault_id: profile.vault_id,
        fingerprint: owner_request.material.fingerprint.clone(),
        key_epoch: 1,
        method: EnrollmentMethod::Transfer,
        owner_transfer_public_key: relay_owner_key.clone(),
        expires_in_seconds: 300,
    };
    let relay_status = InvitationStatus {
        state: EnrollmentState::Approved,
        expires_in_seconds: 300,
        claim: Some(peppy_hosted_api::enrollment::InvitationPublicClaim {
            device: claim_request.device.clone(),
            transfer_public_key: claim_request.transfer_public_key.clone(),
            credential_digest: claim_request.credential_digest.clone(),
            claim_authenticator: claim_request.claim_authenticator.clone(),
        }),
        transcript: Some(EnrollmentTranscript {
            origin: ORIGIN.into(),
            vault_id: profile.vault_id,
            fingerprint: owner_request.material.fingerprint.clone(),
            key_epoch: 1,
            enrollment_id: Uuid::from_u128(7),
            nonce: claim_request.invitation_token_digest,
            owner_transfer_public_key: relay_owner_key,
            recipient_transfer_public_key: claim_request.transfer_public_key,
            signing_public_key: claim_request.device.signing_public_key,
            device_id: claim_request.device.device_id,
            credential_digest: claim_request.credential_digest,
            role: EnrollmentRole::Gateway,
        }),
        encrypted_key_package: None,
        transfer_nonce: None,
        profile: None,
    };

    assert!(
        recipient
            .consume_claim_response(serde_json::to_string(&relay_claim).unwrap())
            .is_err()
    );
    let relay_status = serde_json::to_string(&relay_status).unwrap();
    assert!(recipient.phone_sas(relay_status.clone()).is_err());
    assert!(
        recipient
            .confirm_phone_invitation(relay_status, None)
            .is_err()
    );
    assert!(
        recipient
            .finish_phone_admission(
                serde_json::to_string(&AdmissionComplete {
                    vault_id: profile.vault_id,
                    device_id: claim_request.device.device_id,
                    role: EnrollmentRole::Gateway,
                    material: owner_request.material,
                })
                .unwrap(),
            )
            .is_err()
    );
    assert_ne!(
        qr.transfer_public_key,
        relay_claim.owner_transfer_public_key
    );
    assert_eq!(invitation.transfer_public_key, qr.transfer_public_key);
}

#[test]
fn phone_claim_server_payload_does_not_contain_the_qr_secret() {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    owner
        .create_owner_request(
            "setup".into(),
            "admin".into(),
            "password long enough".into(),
            SECRET.into(),
        )
        .unwrap();
    owner
        .create_phone_invitation(EnrollmentMethod::Transfer)
        .unwrap();
    owner
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id: Uuid::from_u128(7),
                expires_in_seconds: 300,
            })
            .unwrap(),
        )
        .unwrap();
    let qr: PhonePairingQr = parse(&owner.get_qr_payload().unwrap()).unwrap();
    let mut recipient =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Android, "phone".into()).unwrap();
    let server_payload = recipient
        .claim_phone_invitation(serde_json::to_string(&qr).unwrap())
        .unwrap();

    assert!(!server_payload.contains(&qr.invitation_token));
    assert!(
        serde_json::from_str::<serde_json::Value>(&server_payload)
            .unwrap()
            .get("invitation_token")
            .is_none()
    );
}

#[test]
fn claimant_status_descriptor_is_transport_only_and_local_cancel_clears_it() {
    let (mut recipient, approved, _) = phone_roundtrip();
    let descriptor: serde_json::Value =
        serde_json::from_str(&recipient.phone_status_request().unwrap()).unwrap();
    let invitation_id = approved.transcript.as_ref().unwrap().enrollment_id;
    assert_eq!(descriptor["method"], "GET");
    assert_eq!(
        descriptor["path"],
        format!("/v1/enrollment/invitations/{invitation_id}")
    );
    assert!(
        descriptor["headers"]["Peppy-Claim-Secret"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(descriptor.get("invitation_token").is_none());
    recipient.cancel_phone_flow().unwrap();
    assert!(recipient.phone_status_request().is_err());
    assert!(recipient.cancel_phone_flow().is_err());
}

#[test]
fn owner_finish_binds_checkpoint_ids_and_keeps_wrong_secret_unusable() {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    let request: ClaimInstanceRequest = parse(
        &owner
            .create_owner_request(
                "setup".into(),
                "admin".into(),
                "password long enough".into(),
                SECRET.into(),
            )
            .unwrap(),
    )
    .unwrap();
    let profile: KeyProfile = serde_json::from_value(request.material.profile.clone()).unwrap();
    let session = peppy_hosted_api::enrollment::InstanceSession {
        session_token: Some("session".into()),
        csrf_token: None,
        expires_in_seconds: 60,
    };
    let wrong = ClaimInstanceResponse {
        vault_id: request.device.device_id,
        device_id: request.device.device_id,
        replayed: false,
        session: session.clone(),
    };
    assert!(
        owner
            .finish_owner_admission(serde_json::to_string(&wrong).unwrap(), SECRET.into())
            .is_err()
    );
    let response = ClaimInstanceResponse {
        vault_id: profile.vault_id,
        device_id: request.device.device_id,
        replayed: false,
        session,
    };
    assert!(
        owner
            .finish_owner_admission(
                serde_json::to_string(&response).unwrap(),
                "wrong secret".into()
            )
            .is_err()
    );
    let browser_response = ClaimInstanceResponse {
        session: peppy_hosted_api::enrollment::InstanceSession {
            session_token: None,
            csrf_token: Some("csrf".into()),
            expires_in_seconds: 60,
        },
        ..response
    };
    let identity = owner
        .finish_owner_admission(
            serde_json::to_string(&browser_response).unwrap(),
            SECRET.into(),
        )
        .unwrap();
    assert_eq!(identity.metadata().vault_id, profile.vault_id);
    assert_eq!(identity.metadata().device_id, response.device_id);
    assert_eq!(identity.metadata().header.profile, profile);
    assert_eq!(
        identity.device_credential_for_native_secure_store().len(),
        96
    );
}

#[test]
fn resumed_owner_rejects_a_different_passphrase_before_building_a_request() {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    let first = owner
        .create_owner_request(
            "setup".into(),
            "admin".into(),
            "password long enough".into(),
            SECRET.into(),
        )
        .unwrap();
    let checkpoint = owner.checkpoint().unwrap();
    let mut resumed = EnrollmentClient::restore(checkpoint).unwrap();

    assert!(
        resumed
            .create_owner_request(
                "setup".into(),
                "admin".into(),
                "password long enough".into(),
                "wrong secret with enough separate words".into(),
            )
            .is_err()
    );
    assert_eq!(
        resumed
            .create_owner_request(
                "setup".into(),
                "admin".into(),
                "password long enough".into(),
                SECRET.into()
            )
            .unwrap(),
        first
    );
}

#[test]
fn first_owner_rejects_weak_passphrases_before_checkpointing_material() {
    let mut client =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    for passphrase in ["", "weak", "alpha alpha charlie delta echo foxtrot"] {
        assert!(
            client
                .create_owner_request(
                    "setup".into(),
                    "admin".into(),
                    "password long enough".into(),
                    passphrase.into()
                )
                .is_err()
        );
    }
    assert!(
        client
            .create_owner_request(
                "setup".into(),
                "admin".into(),
                "password long enough".into(),
                SECRET.into()
            )
            .is_ok()
    );
}

#[test]
fn first_owner_can_build_an_open_claim_without_a_setup_token() {
    let mut client =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    let request: ClaimInstanceRequest = parse(
        &client
            .create_owner_request(
                String::new(),
                "admin".into(),
                "password long enough".into(),
                SECRET.into(),
            )
            .unwrap(),
    )
    .unwrap();

    assert!(request.setup_token.is_empty());
    assert!(!client.checkpoint().unwrap().is_empty());
}

#[test]
fn existing_owner_can_create_an_invitation_without_entering_fresh_owner_flow() {
    let mut fresh =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    let request: ClaimInstanceRequest = parse(
        &fresh
            .create_owner_request(
                "setup".into(),
                "admin".into(),
                "password long enough".into(),
                SECRET.into(),
            )
            .unwrap(),
    )
    .unwrap();
    let profile: KeyProfile = serde_json::from_value(request.material.profile).unwrap();
    let header: VaultCheckHeader =
        serde_json::from_slice(&decode_b64(&request.material.check_header).unwrap()).unwrap();
    let mut owner = EnrollmentClient::for_existing_owner(
        ORIGIN.into(),
        ClientKind::Browser,
        "existing".into(),
        profile.clone(),
        header.clone(),
    )
    .unwrap();
    assert!(
        owner
            .create_owner_request(
                "setup".into(),
                "admin".into(),
                "password long enough".into(),
                SECRET.into()
            )
            .is_err()
    );
    let invitation: CreateInvitationRequest = parse(
        &owner
            .create_phone_invitation(EnrollmentMethod::Transfer)
            .unwrap(),
    )
    .unwrap();
    owner
        .consume_created_invitation(
            serde_json::to_string(&InvitationCreated {
                invitation_id: Uuid::new_v4(),
                expires_in_seconds: 60,
            })
            .unwrap(),
        )
        .unwrap();
    let qr: PhonePairingQr = parse(&owner.get_qr_payload().unwrap()).unwrap();
    assert_eq!(qr.transfer_public_key, invitation.transfer_public_key);
    assert_eq!(profile.vault_id, header.profile.vault_id);
}

#[test]
fn manual_finish_pins_challenge_and_retries_after_wrong_secret() {
    let mut owner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "owner".into()).unwrap();
    let owner_request: ClaimInstanceRequest = parse(
        &owner
            .create_owner_request(
                "setup".into(),
                "admin".into(),
                "password long enough".into(),
                SECRET.into(),
            )
            .unwrap(),
    )
    .unwrap();
    let profile: KeyProfile =
        serde_json::from_value(owner_request.material.profile.clone()).unwrap();
    let mut joiner =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Android, "phone".into()).unwrap();
    let request: AdmissionChallengeRequest = parse(
        &joiner
            .manual_challenge_request(Some(profile.vault_id.to_string()), None)
            .unwrap(),
    )
    .unwrap();
    let challenge = AdmissionChallenge {
        enrollment_id: Uuid::from_u128(8),
        origin: ORIGIN.into(),
        vault_id: profile.vault_id,
        profile: owner_request.material.profile.clone(),
        fingerprint: owner_request.material.fingerprint.clone(),
        key_epoch: profile.key_epoch,
        device: request.device,
        requested_role: EnrollmentRole::Gateway,
        nonce: URL_SAFE_NO_PAD.encode([2; 32]),
        credential_digest: request.credential_digest,
        expires_in_seconds: 60,
    };
    joiner
        .complete_manual_challenge_request(
            serde_json::to_string(&challenge).unwrap(),
            SECRET.into(),
        )
        .unwrap();
    let complete = AdmissionComplete {
        vault_id: profile.vault_id,
        device_id: challenge.device.device_id,
        role: EnrollmentRole::Gateway,
        material: owner_request.material,
    };
    assert!(
        joiner
            .finish_manual_admission(
                serde_json::to_string(&complete).unwrap(),
                "wrong secret".into()
            )
            .is_err()
    );
    let identity = joiner
        .finish_manual_admission(serde_json::to_string(&complete).unwrap(), SECRET.into())
        .unwrap();
    assert_eq!(identity.metadata().device_id, challenge.device.device_id);
}

#[test]
fn vault_invite_links_accept_only_canonical_safe_origins_and_tokens() {
    let token = URL_SAFE_NO_PAD.encode([9; 32]);
    let invite = EnrollmentClient::parse_vault_invite_link(&format!(
        "https://enroll.example/#invite={token}"
    ))
    .unwrap();
    assert_eq!(invite.origin, "https://enroll.example");
    assert_eq!(invite.invite_token, token);
    for link in [
        format!("https://user@enroll.example/#invite={token}"),
        format!("https://enroll.example/?x=1#invite={token}"),
        "https://enroll.example/#invite=short".into(),
        format!("https://enroll.example/#other={token}"),
        format!("http://example.test/#invite={token}"),
        format!("http://localhost:8080/#invite={token}"),
        format!("http://127.0.0.1/#invite={token}"),
    ] {
        assert!(
            EnrollmentClient::parse_vault_invite_link(&link).is_err(),
            "{link}"
        );
    }
}

#[test]
fn vault_request_recovery_preserves_acceptance_and_owner_material() {
    let token = URL_SAFE_NO_PAD.encode([3; 32]);
    let mut client =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Android, "phone".into()).unwrap();
    let first = client
        .begin_vault_request(ORIGIN.into(), token, "Taylor".into())
        .unwrap();
    let retry = client
        .begin_vault_request(
            ORIGIN.into(),
            URL_SAFE_NO_PAD.encode([4; 32]),
            "Other".into(),
        )
        .unwrap();
    assert_eq!(first, retry);
    let submit: SubmitVaultRequest = parse(&first).unwrap();
    assert!(
        client
            .create_vault_request("taylor".into(), "password-password".into(), SECRET.into())
            .is_err()
    );
    assert!(!client.vault_request_accepted());
    assert!(!client.has_prepared_owner_material());
    client
        .accept_vault_request_created(
            serde_json::to_string(&VaultRequestCreated {
                request_id: submit.request_id,
                expires_in_seconds: 60,
            })
            .unwrap(),
        )
        .unwrap();
    assert!(client.vault_request_accepted());
    let create = client
        .create_vault_request("taylor".into(), "password-password".into(), SECRET.into())
        .unwrap();
    assert!(client.has_prepared_owner_material());
    let retried_create = client
        .create_vault_request("taylor".into(), "password-password".into(), SECRET.into())
        .unwrap();
    assert_eq!(create, retried_create);
    let create: CreateVaultRequest = parse(&create).unwrap();
    let retried_create: CreateVaultRequest = parse(&retried_create).unwrap();
    assert_eq!(create.operation_id, retried_create.operation_id);
    assert_eq!(create.material.profile, retried_create.material.profile);
    assert_eq!(create.device, retried_create.device);
    let checkpoint = client.checkpoint().unwrap();
    let mut restored = EnrollmentClient::restore(checkpoint).unwrap();
    assert_eq!(
        restored.pending_vault_request().unwrap().1,
        submit.request_id.to_string()
    );
    assert_eq!(restored.vault_request_header().unwrap().len(), 43);
    assert!(restored.vault_request_accepted());
    assert!(restored.has_prepared_owner_material());
    let approved = VaultRequestStatus {
        request_id: submit.request_id,
        state: VaultRequestState::Approved,
        expires_in_seconds: 60,
    };
    assert_eq!(
        restored
            .parse_vault_request_status(serde_json::to_string(&approved).unwrap())
            .unwrap(),
        "approved"
    );
    let wrong = VaultRequestStatus {
        request_id: Uuid::new_v4(),
        ..approved
    };
    assert!(
        restored
            .parse_vault_request_status(serde_json::to_string(&wrong).unwrap())
            .is_err()
    );
    assert!(restored.vault_request_accepted());
    let completed = VaultRequestStatus {
        request_id: submit.request_id,
        state: VaultRequestState::Completed,
        expires_in_seconds: 60,
    };
    restored
        .parse_vault_request_status(serde_json::to_string(&completed).unwrap())
        .unwrap();
    let recovered_json = restored
        .create_vault_request("taylor".into(), "password-password".into(), SECRET.into())
        .unwrap();
    let recovered_create: CreateVaultRequest = parse(&recovered_json).unwrap();
    assert_eq!(recovered_create.operation_id, create.operation_id);
    assert_eq!(recovered_create.material.profile, create.material.profile);
    assert!(!restored.is_pending_owner_creation_for_origin(ORIGIN));
    restored.clear_vault_request();
    assert!(!restored.is_pending_owner_creation_for_origin(ORIGIN));
}

#[test]
fn restored_unaccepted_request_requires_matching_status_before_create() {
    let token = URL_SAFE_NO_PAD.encode([7; 32]);
    let mut client = EnrollmentClient::new(ORIGIN.into(), ClientKind::Ios, "phone".into()).unwrap();
    let submit: SubmitVaultRequest = parse(
        &client
            .begin_vault_request(ORIGIN.into(), token, "Taylor".into())
            .unwrap(),
    )
    .unwrap();
    let mut restored = EnrollmentClient::restore(client.checkpoint().unwrap()).unwrap();

    assert!(!restored.vault_request_accepted());
    assert!(
        restored
            .create_vault_request("taylor".into(), "password-password".into(), SECRET.into())
            .is_err()
    );
    assert!(
        restored
            .parse_vault_request_status(
                serde_json::to_string(&VaultRequestStatus {
                    request_id: Uuid::new_v4(),
                    state: VaultRequestState::Approved,
                    expires_in_seconds: 60,
                })
                .unwrap(),
            )
            .is_err()
    );
    assert!(!restored.vault_request_accepted());

    restored
        .parse_vault_request_status(
            serde_json::to_string(&VaultRequestStatus {
                request_id: submit.request_id,
                state: VaultRequestState::Approved,
                expires_in_seconds: 60,
            })
            .unwrap(),
        )
        .unwrap();
    assert!(restored.vault_request_accepted());
    assert!(
        restored
            .create_vault_request("taylor".into(), "password-password".into(), SECRET.into())
            .is_ok()
    );
}

#[test]
fn vault_creation_normalizes_username_before_checkpoint_retries() {
    let token = URL_SAFE_NO_PAD.encode([8; 32]);
    let mut client =
        EnrollmentClient::new(ORIGIN.into(), ClientKind::Desktop, "desktop".into()).unwrap();
    let submit: SubmitVaultRequest = parse(
        &client
            .begin_vault_request(ORIGIN.into(), token, "Taylor".into())
            .unwrap(),
    )
    .unwrap();
    client
        .accept_vault_request_created(
            serde_json::to_string(&VaultRequestCreated {
                request_id: submit.request_id,
                expires_in_seconds: 60,
            })
            .unwrap(),
        )
        .unwrap();
    let first: CreateVaultRequest = parse(
        &client
            .create_vault_request(" Taylor ".into(), "password-password".into(), SECRET.into())
            .unwrap(),
    )
    .unwrap();
    let mut restored = EnrollmentClient::restore(client.checkpoint().unwrap()).unwrap();
    let retry: CreateVaultRequest = parse(
        &restored
            .create_vault_request("TAYLOR".into(), "password-password".into(), SECRET.into())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(first.username, "taylor");
    assert_eq!(first.operation_id, retry.operation_id);
    assert_eq!(first.username, retry.username);
    assert!(
        restored
            .create_vault_request("   ".into(), "password-password".into(), SECRET.into())
            .is_err()
    );
}
