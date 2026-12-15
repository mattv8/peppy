use super::*;
use peppy_client_core::SendRefusalReason;

#[test]
fn rcs_read_methods_fail_closed_on_a_fresh_client() {
    let path = std::env::temp_dir().join(format!("rcs-read-mobile-{}.db", uuid::Uuid::new_v4()));
    let vault = uuid::Uuid::new_v4();
    let client = open_at(&path, &vault.to_string(), &uuid::Uuid::new_v4().to_string());
    assert!(client.pending_rcs_read_effects(1, 16).unwrap().is_empty());
    assert_eq!(
        client.begin_rcs_read_attempt("missing".into(), 1).unwrap(),
        NativeRcsReadAttemptDecision::Wait
    );
    assert_eq!(
        client.apply_rcs_read_markers(vec![]).unwrap(),
        NativeRcsReadMarkerReport {
            marked: 0,
            more: false,
            accepted: false
        }
    );
    client
        .finish_rcs_read_attempt("missing".into(), 1, NativeRcsReadOutcome::Marked)
        .unwrap();
    let profile = KeyProfile::new(vault, 1).unwrap();
    let root = peppy_crypto::derive_root_key("passphrase", &profile).unwrap();
    let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
    with_client(&client.client, |core| {
        core.unlock(&profile, &header, "passphrase")?;
        let mut settings = core.gateway_settings()?;
        settings.sms_sync_enabled = true;
        settings.phone_read_enabled = true;
        core.set_gateway_settings(settings)
    })
    .unwrap();
    assert_eq!(
        client.begin_rcs_read_attempt("missing".into(), 1).unwrap(),
        NativeRcsReadAttemptDecision::Dropped
    );
}

#[test]
fn rcs_read_outcomes_map_every_variant() {
    for (native, core) in [
        (
            NativeRcsReadOutcome::Marked,
            peppy_client_core::RcsReadOutcome::Marked,
        ),
        (
            NativeRcsReadOutcome::AlreadyRead,
            peppy_client_core::RcsReadOutcome::AlreadyRead,
        ),
        (
            NativeRcsReadOutcome::NotLatest,
            peppy_client_core::RcsReadOutcome::NotLatest,
        ),
        (
            NativeRcsReadOutcome::NotLatestFromMe,
            peppy_client_core::RcsReadOutcome::NotLatestFromMe,
        ),
        (
            NativeRcsReadOutcome::Rejected,
            peppy_client_core::RcsReadOutcome::Rejected,
        ),
        (
            NativeRcsReadOutcome::Busy,
            peppy_client_core::RcsReadOutcome::Busy,
        ),
        (
            NativeRcsReadOutcome::Unavailable,
            peppy_client_core::RcsReadOutcome::Unavailable,
        ),
        (
            NativeRcsReadOutcome::OutcomeUnknown,
            peppy_client_core::RcsReadOutcome::OutcomeUnknown,
        ),
    ] {
        assert_eq!(rcs_read_outcome(native), core);
    }
}

#[test]
fn rcs_read_attempt_decision_preserves_permit_fields() {
    let core = peppy_client_core::RcsReadAttemptDecision::Permit {
        google_conversation_id: "chat".into(),
        accepted_latest_ids: vec!["one".into(), "two".into()],
        attempt_token: 42,
    };
    assert_eq!(
        native_rcs_read_attempt_decision(core),
        NativeRcsReadAttemptDecision::Permit {
            google_conversation_id: "chat".into(),
            accepted_latest_ids: vec!["one".into(), "two".into()],
            attempt_token: 42,
        }
    );
    assert_eq!(
        native_rcs_read_attempt_decision(peppy_client_core::RcsReadAttemptDecision::Wait),
        NativeRcsReadAttemptDecision::Wait
    );
    assert_eq!(
        native_rcs_read_attempt_decision(peppy_client_core::RcsReadAttemptDecision::Dropped),
        NativeRcsReadAttemptDecision::Dropped
    );
}

#[test]
fn native_open_rejects_invalid_ids_and_key_length() {
    let valid = uuid::Uuid::new_v4().to_string();
    let config = |vault_id: String, device_id: String, database_key: Vec<u8>| NativeOpenConfig {
        database_path: "unused.db".into(),
        vault_id,
        device_id,
        database_key,
    };
    assert!(matches!(
        open_native_client(config("bad".into(), valid.clone(), vec![7; 32])),
        Err(MobileBindingsError::InvalidRequest)
    ));
    assert!(matches!(
        open_native_client(config(valid.clone(), "bad".into(), vec![7; 32])),
        Err(MobileBindingsError::InvalidRequest)
    ));
    assert!(matches!(
        open_native_client(config(valid.clone(), valid, vec![7; 31])),
        Err(MobileBindingsError::InvalidDatabaseKey)
    ));
}

/// Seeded network conversations never reach the mobile lists or history. Mobile exports no
/// search method; the core still indexes the seeded message, so the seed is searchable and the
/// absence from mobile is not an empty fixture.
#[test]
fn network_conversations_stay_out_of_mobile_lists_history_and_search() {
    use peppy_client_core::networks::payload::{
        NetworkConversation, NetworkConversationKind, NetworkDirection, NetworkMessage,
        NetworkPlaceholder, network_conversation_id, network_message_id,
    };
    use peppy_client_core::{LocalSearchRequest, NetworkSeed, SearchKind};

    let path = std::env::temp_dir().join(format!("network-mobile-{}.db", uuid::Uuid::new_v4()));
    let vault = uuid::Uuid::new_v4();
    let client = open_at(&path, &vault.to_string(), &uuid::Uuid::new_v4().to_string());
    let profile = KeyProfile::new(vault, 1).unwrap();
    let header = peppy_crypto::create_vault_check_header(
        &peppy_crypto::derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    with_client(&client.client, |core| {
        core.unlock(&profile, &header, "passphrase")
    })
    .unwrap();
    let carrier = client
        .capture_incoming(NativeIncomingSms {
            conversation_id: None,
            sender_address: "+15550004444".into(),
            body: "carrier body".into(),
            provider_message_id: Some("carrier-mobile".into()),
            imported: false,
        })
        .unwrap();

    let conversation = NetworkConversation {
        conversation_id: network_conversation_id("whatsapp", "acct-1", "chat-1"),
        network: "whatsapp".into(),
        account_id: "acct-1".into(),
        remote_ref: "chat-1".into(),
        kind: NetworkConversationKind::Direct,
        title: "Alice".into(),
        participants: Vec::new(),
        ephemeral_timer_s: None,
        updated_at_ms: 20,
    };
    let message = NetworkMessage {
        message_id: network_message_id("whatsapp", "acct-1", "chat-1", "m1"),
        conversation_id: conversation.conversation_id,
        conversation_ref: "chat-1".into(),
        network: "whatsapp".into(),
        account_id: "acct-1".into(),
        remote_id: "m1".into(),
        request_id: None,
        direction: NetworkDirection::Incoming,
        sender_ref: "alice".into(),
        sender_name: Some("Alice".into()),
        body: "network lamp body".into(),
        reply_to_remote_id: None,
        sent_at_ms: 10,
        attachments: Vec::new(),
        placeholder: NetworkPlaceholder::None,
        imported: false,
    };
    let network_id = conversation.conversation_id.to_string();
    with_client(&client.client, |core| {
        let mut seed = NetworkSeed::register(core, DeviceId::new(), vec!["whatsapp".into()])?;
        seed.conversation(conversation.clone())?;
        seed.message(message.clone())
    })
    .unwrap();

    let listed: Vec<String> = client
        .list_conversations()
        .unwrap()
        .into_iter()
        .map(|item| item.conversation_id)
        .collect();
    assert_eq!(listed, vec![carrier.conversation_id.clone()]);
    assert!(client.messages(network_id.clone()).unwrap().is_empty());
    assert_eq!(
        client
            .messages(carrier.conversation_id.clone())
            .unwrap()
            .len(),
        1
    );

    let hits = with_client(&client.client, |core| {
        core.search_local(LocalSearchRequest {
            query: "lamp".into(),
            kind: Some(SearchKind::Message),
            cursor: None,
            limit: None,
        })
    })
    .unwrap();
    assert!(
        hits.items.iter().any(|hit| matches!(
            hit,
            peppy_client_core::LocalSearchHit::Message { conversation_id, .. }
                if conversation_id == &network_id
        )),
        "the seeded message must be searchable in the core"
    );
}

#[test]
fn manifest_binding_validates_flags_and_maps_begin_and_progress() {
    let path = std::env::temp_dir().join(format!("manifest-binding-{}.db", uuid::Uuid::new_v4()));
    let vault = uuid::Uuid::new_v4().to_string();
    let device = uuid::Uuid::new_v4().to_string();
    let client = open_at(&path, &vault, &device);
    // Captured rows are sealed (and so listed as outbox envelopes) only once the vault is unlocked.
    let profile = KeyProfile::new(uuid::Uuid::parse_str(&vault).unwrap(), 1).unwrap();
    let header = peppy_crypto::create_vault_check_header(
        &peppy_crypto::derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    with_client(&client.client, |core| {
        core.unlock(&profile, &header, "passphrase")
    })
    .unwrap();
    client
        .capture_incoming(NativeIncomingSms {
            conversation_id: None,
            sender_address: "+15550003333".into(),
            body: "held record".into(),
            provider_message_id: Some("held-1".into()),
            imported: false,
        })
        .unwrap();
    let envelope =
        with_client(&client.client, |core| Ok(core.pending_outbox()?.remove(0))).unwrap();
    with_client(&client.client, |core| {
        core.ingest(&envelope, peppy_client_core::Cursor(1))
            .map(|_| ())
    })
    .unwrap();
    let digest: String = envelope
        .wire_digest()
        .unwrap()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let entry = |flags: u8, digest: String| NativeSnapshotManifestEntry {
        cursor: "1".into(),
        digest,
        flags,
    };
    // An unflagged entry for a held plain record verifies through the binding.
    let progress = client
        .begin_snapshot_with_manifest("1".into(), 1, None)
        .unwrap();
    assert!(progress.manifest);
    let page = client
        .append_snapshot_manifest(progress.generation, vec![entry(0, digest.clone())])
        .unwrap();
    assert_eq!(page.missing, 0);
    // Each header flag reaches the core: a flagged entry never verifies, so it is missing.
    for flags in [1u8, 2] {
        let progress = client
            .begin_snapshot_with_manifest("1".into(), 1, None)
            .unwrap();
        let page = client
            .append_snapshot_manifest(progress.generation, vec![entry(flags, digest.clone())])
            .unwrap();
        assert_eq!(page.missing, 1, "flags {flags} must reach the core");
    }
    // Only 0..=3 are valid; 4 is rejected before the core sees it.
    let progress = client
        .begin_snapshot_with_manifest("1".into(), 1, None)
        .unwrap();
    assert!(matches!(
        client.append_snapshot_manifest(progress.generation, vec![entry(4, digest.clone())]),
        Err(MobileBindingsError::InvalidRequest)
    ));
    assert!(matches!(
        client.append_snapshot_manifest(progress.generation, vec![entry(0, "AA".repeat(32))]),
        Err(MobileBindingsError::InvalidRequest)
    ));
    assert!(matches!(
        client.begin_snapshot_with_manifest("1000001".into(), 1_000_001, None),
        Err(MobileBindingsError::SnapshotTooLarge)
    ));
    assert!(
        !client
            .begin_snapshot("1".into(), 1, NativeSnapshotPurpose::Resync)
            .unwrap()
            .manifest
    );
    drop(client);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn manifest_hex_digest_rejects_noncanonical_input() {
    assert_eq!(hex_digest(&"00".repeat(32)).unwrap(), [0; 32]);
    assert!(matches!(
        hex_digest(&"AA".repeat(32)),
        Err(MobileBindingsError::InvalidRequest)
    ));
    assert!(matches!(
        hex_digest("0"),
        Err(MobileBindingsError::InvalidRequest)
    ));
    assert!(matches!(
        hex_digest(&"gg".repeat(32)),
        Err(MobileBindingsError::InvalidRequest)
    ));
}

#[test]
fn permit_view_keeps_new_blocks_non_authorising() {
    let blocked_states = [
        (
            PermitBlock::RouteUnavailable,
            NativePermitState::RouteUnavailable,
        ),
        (PermitBlock::UnknownRoute, NativePermitState::UnknownRoute),
        (
            PermitBlock::MappingUnproven,
            NativePermitState::MappingUnproven,
        ),
        (
            PermitBlock::CarrierOnlyProofUnavailable,
            NativePermitState::CarrierOnlyProofUnavailable,
        ),
        (
            PermitBlock::CancellationRequested,
            NativePermitState::CancellationRequested,
        ),
        (PermitBlock::RuleHeld, NativePermitState::RuleHeld),
        (
            PermitBlock::GroupRefused(SendRefusalReason::UpdateRequired),
            NativePermitState::GroupUpdateRequired,
        ),
        (
            PermitBlock::GroupRefused(SendRefusalReason::Withdrawn),
            NativePermitState::GroupWithdrawn,
        ),
    ];

    for (block, expected_state) in blocked_states {
        let permit = permit_view(PermitDecision::Blocked(block));
        assert_eq!(permit.state, expected_state);
        assert_eq!(permit.command, None);
        assert_eq!(permit.existing_send_state, None);
    }
}

#[test]
fn already_attempted_core_error_is_a_conflict_without_authority() {
    assert!(matches!(
        MobileBindingsError::from(CoreError::AlreadyAttempted(SendState::AttemptRecorded)),
        MobileBindingsError::Conflict,
    ));

    let permit = permit_view(PermitDecision::AlreadyAttempted(SendState::AttemptRecorded));
    assert_eq!(permit.state, NativePermitState::AlreadyAttempted);
    assert_eq!(permit.command, None);
    assert_eq!(
        permit.existing_send_state.as_deref(),
        Some("AttemptRecorded")
    );
}

/// Removes a temporary database, its SQLite sidecars and its `.media` root when the test ends,
/// including after a failed assertion. Declare it before any client that opens the database.
struct TempDatabase(std::path::PathBuf);

impl TempDatabase {
    fn new(file_name: String) -> Self {
        Self(std::env::temp_dir().join(file_name))
    }
}

impl std::ops::Deref for TempDatabase {
    type Target = std::path::Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<std::path::Path> for TempDatabase {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDatabase {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let mut name = self.0.clone().into_os_string();
            name.push(suffix);
            let _ = std::fs::remove_file(std::path::PathBuf::from(name));
        }
        let mut media = self.0.clone().into_os_string();
        media.push(".media");
        let _ = std::fs::remove_dir_all(std::path::PathBuf::from(media));
    }
}

/// Removes a temporary directory tree when the test ends, including after a failed assertion.
struct TempRoot(std::path::PathBuf);

impl TempRoot {
    fn new(name: String) -> Self {
        Self(std::env::temp_dir().join(name))
    }
}

impl std::ops::Deref for TempRoot {
    type Target = std::path::Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<std::path::Path> for TempRoot {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn native_retention_response_validates_full_identity() {
    let path = TempDatabase::new(format!(
        "peppy-mobile-retention-{}.db",
        uuid::Uuid::new_v4()
    ));
    let device_id = uuid::Uuid::new_v4().to_string();
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id: uuid::Uuid::new_v4().to_string(),
        device_id: device_id.clone(),
        database_key: vec![6; 32],
    })
    .unwrap();
    assert!(!client.attachment_retention_protocol_enabled().unwrap());
    client
        .configure_attachment_retention_protocol(true)
        .unwrap();
    assert!(client.attachment_retention_protocol_enabled().unwrap());
    assert!(!client.attachment_retention_preparation_pending().unwrap());
    let pending = client
        .begin_attachment_retention_use(
            uuid::Uuid::new_v4().to_string(),
            NativeAttachmentUseKind::PendingSend,
        )
        .unwrap();
    assert_eq!(pending.device_id, device_id);
    assert!(client.attachment_retention_preparation_pending().unwrap());
    assert_eq!(
        client.prepare_attachment_retention_operations(10).unwrap(),
        vec![pending.clone()]
    );
    assert!(
        client
            .apply_attachment_retention_response(NativeAttachmentUseResponse {
                use_id: pending.use_id.clone(),
                attachment_id: pending.attachment_id.clone(),
                device_id: uuid::Uuid::new_v4().to_string(),
                kind: pending.kind,
                state: NativeAttachmentUseState::Registered,
            })
            .is_err()
    );
    client
        .apply_attachment_retention_response(NativeAttachmentUseResponse {
            use_id: pending.use_id,
            attachment_id: pending.attachment_id,
            device_id,
            kind: pending.kind,
            state: NativeAttachmentUseState::Registered,
        })
        .unwrap();
    assert!(
        client
            .pending_attachment_retention_operations()
            .unwrap()
            .is_empty()
    );
    assert!(
        client
            .prepare_attachment_retention_operations(10)
            .unwrap()
            .is_empty()
    );
    assert!(!client.attachment_retention_preparation_pending().unwrap());
}

#[test]
fn native_transport_strings_match_carrier_dispatch_contract() {
    assert_eq!(transport_name(Transport::Sms), "sms");
    assert_eq!(transport_name(Transport::Mms), "mms");
    assert_eq!(transport_name(Transport::Rcs), "rcs");
}
#[test]
fn mms_own_address_forwards_to_core() {
    let path = TempDatabase::new(format!("peppy-mobile-mms-own-{}.db", uuid::Uuid::new_v4()));
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id: uuid::Uuid::new_v4().to_string(),
        device_id: uuid::Uuid::new_v4().to_string(),
        database_key: vec![7; 32],
    })
    .unwrap();
    assert_eq!(client.mms_own_address("sim-1".into()).unwrap(), None);
    client
        .set_mms_own_address("sim-1".into(), "+15555550100".into())
        .unwrap();
    assert_eq!(
        client.mms_own_address("sim-1".into()).unwrap(),
        Some("+15555550100".to_string())
    );
}
#[test]
fn contact_repair_and_projection_status_forward_to_core() {
    let path = TempDatabase::new(format!("peppy-mobile-repair-{}.db", uuid::Uuid::new_v4()));
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id: uuid::Uuid::new_v4().to_string(),
        device_id: uuid::Uuid::new_v4().to_string(),
        database_key: vec![9; 32],
    })
    .unwrap();
    assert!(!client.contact_repair_required().unwrap());
    client.request_contact_repair().unwrap();
    assert!(client.contact_repair_required().unwrap());
    assert_eq!(client.snapshot_projection_status().unwrap(), None);
    // A zero-record compaction snapshot promotes and clears the latch.
    let progress = client
        .begin_snapshot_with_compaction(
            "0".into(),
            0,
            NativeSnapshotPurpose::Resync,
            Some("3".into()),
        )
        .unwrap();
    client.finish_snapshot(progress.generation).unwrap();
    client.apply_pending(100).unwrap();
    let status = client.snapshot_projection_status().unwrap().unwrap();
    assert_eq!(status.state, NativeSnapshotProjectionState::Promoted);
    assert_eq!(status.reason, None);
    assert!(!client.contact_repair_required().unwrap());
}

fn rcs_client() -> (TempDatabase, Arc<NativeClient>, String) {
    let path = TempDatabase::new(format!("peppy-mobile-rcs-{}.db", uuid::Uuid::new_v4()));
    let vault_id = uuid::Uuid::new_v4().to_string();
    let gateway_device_id = uuid::Uuid::new_v4().to_string();
    let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id,
        device_id: gateway_device_id.clone(),
        database_key: vec![10; 32],
    })
    .unwrap();
    client
        .unlock(
            material.profile_json,
            material.header_json,
            "test passphrase".into(),
        )
        .unwrap();
    (path, client, gateway_device_id)
}

fn rcs_status(
    gateway_device_id: peppy_client_core::DeviceId,
    state: peppy_client_core::RcsCapabilityState,
    revision: u64,
    observed_at_ms: i64,
) -> peppy_client_core::RcsLinkStatusEvent {
    peppy_client_core::RcsLinkStatusEvent {
        gateway_device_id,
        state,
        availability: state == peppy_client_core::RcsCapabilityState::Linked,
        health: state == peppy_client_core::RcsCapabilityState::Linked,
        phone_responsive: state == peppy_client_core::RcsCapabilityState::Linked,
        observed_at_ms,
        capability_revision: revision,
        feature_bits: 7,
        linked_since_ms: (state == peppy_client_core::RcsCapabilityState::Linked)
            .then_some(observed_at_ms),
    }
}

fn rcs_eligibility(
    gateway_device_id: peppy_client_core::DeviceId,
    conversation_id: peppy_client_core::ConversationId,
    revision: u64,
    observed_at_ms: i64,
) -> peppy_client_core::RcsEligibilityProjection {
    peppy_client_core::RcsEligibilityProjection {
        conversation_id,
        eligibility: peppy_client_core::RcsEligibility::Eligible,
        feature_bits: 3,
        mapping_revision: revision,
        observed_at_ms,
        gateway_device_id,
    }
}

fn publish_rcs(
    client: &NativeClient,
    status: &peppy_client_core::RcsLinkStatusEvent,
    eligibility: &[peppy_client_core::RcsEligibilityProjection],
    now_ms: i64,
) {
    client
        .client
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .publish_rcs_capability(status, eligibility, now_ms)
        .unwrap();
}

#[test]
fn rcs_read_methods_report_missing_invalid_and_closed_without_authority() {
    let (_path, client, gateway_device_id) = rcs_client();
    let conversation_id = uuid::Uuid::new_v4().to_string();

    assert_eq!(
        client
            .rcs_link_status(gateway_device_id.clone(), 1_000)
            .unwrap(),
        None
    );
    assert_eq!(
        client
            .rcs_eligibility_projection(conversation_id, gateway_device_id.clone(), 1_000)
            .unwrap(),
        None
    );
    assert!(
        !client
            .rcs_gateway_supported(gateway_device_id.clone(), 1_000)
            .unwrap()
    );
    assert!(matches!(
        client.rcs_link_status("not-a-uuid".into(), 1_000),
        Err(MobileBindingsError::InvalidRequest)
    ));

    client.dispose().unwrap();
    assert!(matches!(
        client.rcs_gateway_supported(gateway_device_id, 1_000),
        Err(MobileBindingsError::Closed)
    ));
}

#[test]
fn rcs_read_methods_preserve_fresh_status_and_suppress_unavailable_or_unlinked_eligibility() {
    let (_path, client, gateway_device_id) = rcs_client();
    let gateway = parse_id::<peppy_client_core::DeviceId>(&gateway_device_id).unwrap();
    let conversation = peppy_client_core::ConversationId::new();
    let linked = rcs_status(
        gateway,
        peppy_client_core::RcsCapabilityState::Linked,
        1,
        1_000,
    );
    let eligibility = rcs_eligibility(gateway, conversation, 1, 1_000);
    publish_rcs(&client, &linked, std::slice::from_ref(&eligibility), 1_000);

    let status = client
        .rcs_link_status(gateway_device_id.clone(), 1_001)
        .unwrap()
        .unwrap();
    assert_eq!(status.state, NativeRcsLinkState::Linked);
    assert!(status.current);
    assert!(status.availability);
    assert!(status.health);
    assert!(status.phone_responsive);
    assert_eq!(status.observed_at_ms, 1_000);
    assert_eq!(status.capability_revision, 1);
    assert_eq!(status.feature_bits, 7);
    assert!(
        client
            .rcs_gateway_supported(gateway_device_id.clone(), 1_001)
            .unwrap()
    );
    assert_eq!(
        client
            .rcs_eligibility_projection(conversation.to_string(), gateway_device_id.clone(), 1_001,)
            .unwrap()
            .unwrap()
            .eligibility,
        NativeRcsEligibility::Eligible
    );

    let unavailable = rcs_status(
        gateway,
        peppy_client_core::RcsCapabilityState::Unavailable,
        2,
        1_002,
    );
    publish_rcs(&client, &unavailable, &[], 1_002);
    let status = client
        .rcs_link_status(gateway_device_id.clone(), 1_002)
        .unwrap()
        .unwrap();
    assert_eq!(status.state, NativeRcsLinkState::Unavailable);
    assert!(status.current);
    assert!(
        !client
            .rcs_gateway_supported(gateway_device_id.clone(), 1_002)
            .unwrap()
    );
    assert_eq!(
        client
            .rcs_eligibility_projection(conversation.to_string(), gateway_device_id.clone(), 1_002,)
            .unwrap()
            .unwrap()
            .eligibility,
        NativeRcsEligibility::Unknown
    );

    let unlinked = rcs_status(
        gateway,
        peppy_client_core::RcsCapabilityState::Unlinked,
        3,
        1_003,
    );
    publish_rcs(&client, &unlinked, &[], 1_003);
    let status = client
        .rcs_link_status(gateway_device_id.clone(), 1_003)
        .unwrap()
        .unwrap();
    assert_eq!(status.state, NativeRcsLinkState::Unlinked);
    assert!(status.current);
    assert_eq!(
        client
            .rcs_eligibility_projection(conversation.to_string(), gateway_device_id, 1_003)
            .unwrap()
            .unwrap()
            .eligibility,
        NativeRcsEligibility::Unknown
    );
}

#[test]
fn rcs_read_methods_mark_stale_gateway_status_and_future_evidence_not_current() {
    let (_path, client, gateway_device_id) = rcs_client();
    let gateway = parse_id::<peppy_client_core::DeviceId>(&gateway_device_id).unwrap();
    let conversation = peppy_client_core::ConversationId::new();
    let linked = rcs_status(
        gateway,
        peppy_client_core::RcsCapabilityState::Linked,
        1,
        1_000,
    );
    let eligibility = rcs_eligibility(gateway, conversation, 1, 1_000);
    publish_rcs(&client, &linked, std::slice::from_ref(&eligibility), 1_000);

    let mut refreshed = rcs_status(
        gateway,
        peppy_client_core::RcsCapabilityState::Linked,
        2,
        1_000 + peppy_client_core::RCS_CAPABILITY_STALE_MS,
    );
    refreshed.linked_since_ms = Some(1_000);
    publish_rcs(&client, &refreshed, &[], refreshed.observed_at_ms);
    assert_eq!(
        client
            .rcs_eligibility_projection(
                conversation.to_string(),
                gateway_device_id.clone(),
                refreshed.observed_at_ms,
            )
            .unwrap()
            .unwrap()
            .eligibility,
        NativeRcsEligibility::Eligible
    );

    let stale_now = refreshed.observed_at_ms + peppy_client_core::RCS_CAPABILITY_STALE_MS + 1;
    assert!(
        !client
            .rcs_link_status(gateway_device_id.clone(), stale_now)
            .unwrap()
            .unwrap()
            .current
    );
    assert_eq!(
        client
            .rcs_eligibility_projection(
                conversation.to_string(),
                gateway_device_id.clone(),
                stale_now,
            )
            .unwrap()
            .unwrap()
            .eligibility,
        NativeRcsEligibility::Unknown
    );

    let future = rcs_status(
        gateway,
        peppy_client_core::RcsCapabilityState::Linked,
        3,
        2_000,
    );
    let future_eligibility = rcs_eligibility(gateway, conversation, 3, 2_000);
    publish_rcs(
        &client,
        &future,
        std::slice::from_ref(&future_eligibility),
        2_000,
    );
    assert!(
        !client
            .rcs_link_status(gateway_device_id.clone(), 1_999)
            .unwrap()
            .unwrap()
            .current
    );
    assert_eq!(
        client
            .rcs_eligibility_projection(conversation.to_string(), gateway_device_id, 1_999)
            .unwrap()
            .unwrap()
            .eligibility,
        NativeRcsEligibility::Unknown
    );
}

#[test]
fn rcs_status_expiry_boundary_matches_core_freshness() {
    let (_path, client, gateway_device_id) = rcs_client();
    let gateway = parse_id::<peppy_client_core::DeviceId>(&gateway_device_id).unwrap();
    let linked = rcs_status(
        gateway,
        peppy_client_core::RcsCapabilityState::Linked,
        1,
        1_000,
    );
    publish_rcs(&client, &linked, &[], 1_000);

    let status = client
        .rcs_link_status(gateway_device_id.clone(), 1_000)
        .unwrap()
        .unwrap();
    let deadline = status.expires_at_ms.unwrap();
    assert_eq!(
        deadline,
        1_000 + peppy_client_core::RCS_CAPABILITY_STALE_MS + 1
    );
    let current_at = |now_ms| {
        client
            .rcs_link_status(gateway_device_id.clone(), now_ms)
            .unwrap()
            .unwrap()
            .current
    };
    assert!(current_at(deadline - 1));
    assert!(!current_at(deadline));
}

#[test]
fn contact_sync_request_methods_forward_json_to_core() {
    let vault_id = uuid::Uuid::new_v4().to_string();
    let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
    let path = TempDatabase::new(format!(
        "peppy-mobile-contact-sync-{}.db",
        uuid::Uuid::new_v4()
    ));
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id,
        device_id: uuid::Uuid::new_v4().to_string(),
        database_key: vec![9; 32],
    })
    .unwrap();
    client
        .unlock(
            material.profile_json,
            material.header_json,
            "test passphrase".into(),
        )
        .unwrap();

    for result in [
        client.request_contact_sync("{".into()),
        client.contact_sync_request_status("{".into()),
        client.pending_contact_sync_scans("{".into()),
        client.report_contact_sync_blocked("{".into()),
        client.set_contact_scan_request_capability("{".into()),
    ] {
        assert!(matches!(result, Err(MobileBindingsError::InvalidRequest)));
    }

    client.dispose().unwrap();
}

#[test]
fn send_and_quarantine_names_keep_native_contract_strings() {
    let send_states = [
        (SendState::QueuedLocal, "QueuedLocal"),
        (SendState::AcceptedServer, "AcceptedServer"),
        (SendState::PersistedGateway, "PersistedGateway"),
        (SendState::AttemptRecorded, "AttemptRecorded"),
        (SendState::SubmittedToOs, "SubmittedToOs"),
        (SendState::Sent, "Sent"),
        (SendState::Delivered, "Delivered"),
        (SendState::FailedBeforeSubmission, "FailedBeforeSubmission"),
        (SendState::FailedConfirmed, "FailedConfirmed"),
        (SendState::OutcomeUnknown, "OutcomeUnknown"),
    ];
    for (state, name) in send_states {
        assert_eq!(send_state_name(state), name);
    }
    let reasons = [
        (QuarantineReason::MalformedEnvelope, "MalformedEnvelope"),
        (QuarantineReason::WrongVault, "WrongVault"),
        (QuarantineReason::EnvelopeConflict, "EnvelopeConflict"),
        (QuarantineReason::ProfileMismatch, "ProfileMismatch"),
        (
            QuarantineReason::AuthenticationFailed,
            "AuthenticationFailed",
        ),
        (QuarantineReason::InvalidPayload, "InvalidPayload"),
        (QuarantineReason::PayloadConflict, "PayloadConflict"),
    ];
    for (reason, name) in reasons {
        assert_eq!(quarantine_reason_name(reason), name);
    }
}

#[test]
fn cursor_inputs_reject_noncanonical_values_and_accept_canonical_zero() {
    let path = TempDatabase::new(format!("peppy-mobile-cursor-{}.db", uuid::Uuid::new_v4()));
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id: uuid::Uuid::new_v4().to_string(),
        device_id: uuid::Uuid::new_v4().to_string(),
        database_key: vec![5; 32],
    })
    .unwrap();
    // Same canonical parser as the other cursor-bearing native entry points.
    for bad in ["+1", "01", "", "18446744073709551616"] {
        assert!(
            matches!(
                client.begin_snapshot(bad.into(), 0, NativeSnapshotPurpose::Resync),
                Err(MobileBindingsError::InvalidRequest)
            ),
            "begin_snapshot accepted {bad:?}"
        );
        assert!(
            matches!(
                client.ingest_raw(Vec::new(), bad.into()),
                Err(MobileBindingsError::InvalidRequest)
            ),
            "ingest_raw accepted {bad:?}"
        );
    }
    assert!(
        client
            .begin_snapshot("0".into(), 0, NativeSnapshotPurpose::Resync)
            .is_ok()
    );
}

#[test]
fn closed_handle_is_typed() {
    let path = TempDatabase::new(format!("peppy-mobile-{}.db", uuid::Uuid::new_v4()));
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id: uuid::Uuid::new_v4().to_string(),
        device_id: uuid::Uuid::new_v4().to_string(),
        database_key: vec![7; 32],
    })
    .unwrap();
    client.dispose().unwrap();
    assert!(matches!(
        client.list_conversations(),
        Err(MobileBindingsError::Closed)
    ));
}

#[test]
fn conversation_pinning_projects_state_and_validates_requests() {
    let path = std::env::temp_dir().join(format!(
        "peppy-mobile-conversation-pinning-{}.db",
        uuid::Uuid::new_v4()
    ));
    let vault_id = uuid::Uuid::new_v4().to_string();
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id: vault_id.clone(),
        device_id: uuid::Uuid::new_v4().to_string(),
        database_key: vec![7; 32],
    })
    .unwrap();

    let captured = client
        .capture_incoming(NativeIncomingSms {
            conversation_id: None,
            sender_address: "+15555550100".into(),
            body: "pin this conversation".into(),
            provider_message_id: Some("conversation-pinning-1".into()),
            imported: false,
        })
        .unwrap();
    let conversation_id = captured.conversation_id;

    assert!(!client.list_conversations().unwrap()[0].pinned);
    assert!(matches!(
        client.set_conversation_pinned("not-a-conversation-id".into(), true),
        Err(MobileBindingsError::InvalidRequest)
    ));
    assert!(matches!(
        client.set_conversation_pinned(conversation_id.clone(), true),
        Err(MobileBindingsError::KeysUnavailable)
    ));

    let material = create_vault_material(vault_id, "test passphrase".into()).unwrap();
    client
        .unlock(
            material.profile_json,
            material.header_json,
            "test passphrase".into(),
        )
        .unwrap();
    client
        .set_conversation_pinned(conversation_id.clone(), true)
        .unwrap();
    assert_eq!(
        client.list_conversations().unwrap()[0],
        NativeConversation {
            conversation_id,
            unread_count: 1,
            pinned: true,
            rcs_encryption: None,
            rcs_history_gap: false,
        }
    );

    let _ = std::fs::remove_file(path);
}

#[test]
fn sender_blocklist_gateway_methods_forward_to_core() {
    let path = TempDatabase::new(format!(
        "peppy-mobile-sender-blocklist-{}.db",
        uuid::Uuid::new_v4()
    ));
    let vault_id = uuid::Uuid::new_v4().to_string();
    let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id,
        device_id: uuid::Uuid::new_v4().to_string(),
        database_key: vec![7; 32],
    })
    .unwrap();
    client
        .unlock(
            material.profile_json,
            material.header_json,
            "test passphrase".into(),
        )
        .unwrap();

    assert!(
        client
            .publish_sender_blocklist(Some(vec!["+15555550100".into()]), true)
            .unwrap()
    );
    assert!(
        !client
            .publish_sender_blocklist(Some(vec!["+15555550100".into()]), true)
            .unwrap()
    );
    assert_eq!(client.reconcile_provider_archive(Vec::new()).unwrap(), 0);
    assert!(client.pending_sender_unblocks().unwrap().is_empty());
    assert!(client.interrupted_sender_unblocks().unwrap().is_empty());
}

#[test]
fn notification_dismissal_status_publish_forwards_to_core() {
    let path = TempDatabase::new(format!(
        "peppy-mobile-dismissal-status-{}.db",
        uuid::Uuid::new_v4()
    ));
    let vault_id = uuid::Uuid::new_v4().to_string();
    let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
    let client = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id,
        device_id: uuid::Uuid::new_v4().to_string(),
        database_key: vec![7; 32],
    })
    .unwrap();
    client
        .unlock(
            material.profile_json,
            material.header_json,
            "test passphrase".into(),
        )
        .unwrap();
    let facts = NativeGatewayHostFacts {
        wifi_connected: true,
        notification_listener_available: true,
        sms_available: true,
        notification_is_silent: false,
        phone_read_available: true,
        notification_mark_read_available: true,
    };

    // No prior status and no computer dismissals: nothing to publish on either platform.
    assert!(
        !client
            .publish_notification_dismissal_status(
                NativeGatewayPlatform::Android,
                facts.clone(),
                1_000,
            )
            .unwrap()
    );
    assert!(
        !client
            .publish_notification_dismissal_status(NativeGatewayPlatform::Ios, facts, 1_000)
            .unwrap()
    );
}

#[test]
fn admitted_operation_does_not_block_capture_and_survives_dispose() {
    use std::sync::mpsc;
    use std::time::Duration;

    let vault_id = uuid::Uuid::new_v4().to_string();
    let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
    let path = TempDatabase::new(format!("peppy-mobile-lifetime-{}.db", uuid::Uuid::new_v4()));
    let native = open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id,
        device_id: uuid::Uuid::new_v4().to_string(),
        database_key: vec![5; 32],
    })
    .unwrap();
    native
        .unlock(
            material.profile_json,
            material.header_json,
            "test passphrase".into(),
        )
        .unwrap();

    // The paused operation blocks on `release_rx`. Dropping `release_tx`
    // (including during a failed-assertion unwind) also releases it, so a
    // regression fails via the bounded wait below instead of deadlocking.
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let paused = {
        let native = Arc::clone(&native);
        std::thread::spawn(move || {
            with_client(&native.client, |client| {
                entered_tx.send(()).unwrap();
                let _ = release_rx.recv();
                client.list_conversations()
            })
        })
    };
    entered_rx.recv().expect("operation was admitted");

    let (done_tx, done_rx) = mpsc::channel();
    let concurrent = {
        let native = Arc::clone(&native);
        std::thread::spawn(move || {
            let captured = native.capture_incoming(NativeIncomingSms {
                conversation_id: None,
                sender_address: "+15550001111".into(),
                body: "captured while another operation is admitted".into(),
                provider_message_id: Some("lifetime-capture-1".into()),
                imported: false,
            });
            let cursor = native.receive_cursor();
            let _ = done_tx.send((captured, cursor));
        })
    };
    let (captured, cursor) = done_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("capture/status must not wait for an admitted operation");
    concurrent.join().unwrap();
    let captured = captured.unwrap();
    assert!(!captured.duplicate);
    assert_eq!(cursor.unwrap(), "0");

    native.dispose().unwrap();
    assert!(matches!(
        native.receive_cursor(),
        Err(MobileBindingsError::Closed)
    ));
    assert!(matches!(
        native.capture_incoming(NativeIncomingSms {
            conversation_id: None,
            sender_address: "+15550001111".into(),
            body: "after dispose".into(),
            provider_message_id: Some("lifetime-capture-2".into()),
            imported: false,
        }),
        Err(MobileBindingsError::Closed)
    ));
    assert!(matches!(native.dispose(), Err(MobileBindingsError::Closed)));

    release_tx.send(()).unwrap();
    let conversations = paused.join().unwrap().unwrap();
    assert!(
        conversations
            .iter()
            .any(|item| item.conversation_id.to_string() == captured.conversation_id)
    );
}

fn provider_inbox_row(
    id: &str,
    address: &str,
    body: &str,
    date: i64,
    date_sent: i64,
) -> NativeSmsProviderAcquisitionInput {
    NativeSmsProviderAcquisitionInput {
        source: NativeSmsSource {
            source_generation: "install".into(),
            subscription_id: "sim-1".into(),
            provider_message_id: id.into(),
            provider_thread_id: Some("3".into()),
            broadcast_id: None,
        },
        incoming: true,
        sender_address: Some(address.into()),
        recipients: vec![],
        body: body.into(),
        imported: false,
        sent_at_ms: Some(date),
        date_sent_ms: Some(date_sent),
        creator: Some("com.google.android.apps.messaging".into()),
        provider_read: None,
        source_row_fingerprint: format!("fp-{id}-{date}"),
    }
}

#[test]
fn receiver_broadcast_then_provider_row_is_one_message() {
    let path = TempDatabase::new(format!("peppy-sms-c2-{}.db", uuid::Uuid::new_v4()));
    let native = open_at(
        &path,
        &uuid::Uuid::new_v4().to_string(),
        &uuid::Uuid::new_v4().to_string(),
    );
    // Exactly what IncomingCapture.handle sends: no provider source, the SMSC timestamp.
    let smsc = 1_790_879_048_000;
    let broadcast_id = "broadcast:c2".to_string();
    let broadcast = native
        .capture_incoming_timed(
            NativeIncomingSms {
                conversation_id: None,
                sender_address: "+15557654321".into(),
                body: "see you soon".into(),
                provider_message_id: Some(broadcast_id.clone()),
                imported: false,
            },
            Some(smsc),
            Some(smsc - 3_600_000 + 400),
        )
        .unwrap();
    // The default SMS app then writes the inbox row: local receipt `date`, SMSC `date_sent`.
    let row = native
        .begin_sms_provider_acquisition(provider_inbox_row(
            "1",
            "+15557654321",
            "see you soon",
            smsc - 3_600_000 + 413,
            smsc,
        ))
        .unwrap();
    let provider = native.complete_sms_acquisition(row.acquisition_id).unwrap();
    assert_eq!(provider.message_id, broadcast.message_id);
    let messages = native.messages(broadcast.conversation_id.clone()).unwrap();
    assert_eq!(messages.len(), 1);
    // The user sees the local receipt time, not the skewed SMSC time.
    assert_eq!(messages[0].sent_at_ms, Some(smsc - 3_600_000 + 400));
}

#[test]
fn provider_row_then_receiver_broadcast_and_redelivery_are_one_message() {
    let path = TempDatabase::new(format!("peppy-sms-c2b-{}.db", uuid::Uuid::new_v4()));
    let native = open_at(
        &path,
        &uuid::Uuid::new_v4().to_string(),
        &uuid::Uuid::new_v4().to_string(),
    );
    let smsc = 1_790_879_048_000;
    let row = native
        .begin_sms_provider_acquisition(provider_inbox_row(
            "8",
            "+1 (415) 555-2671",
            "ok",
            smsc + 900,
            smsc,
        ))
        .unwrap();
    let provider = native.complete_sms_acquisition(row.acquisition_id).unwrap();
    let broadcast = || NativeIncomingSms {
        conversation_id: None,
        sender_address: "+14155552671".into(),
        body: "ok".into(),
        provider_message_id: Some("broadcast:c2b".into()),
        imported: false,
    };
    let first = native
        .capture_incoming_timed(broadcast(), Some(smsc), Some(smsc + 950))
        .unwrap();
    let redelivered = native
        .capture_incoming_timed(broadcast(), Some(smsc), Some(smsc + 2_000))
        .unwrap();
    assert!(first.duplicate && redelivered.duplicate);
    assert_eq!(first.message_id, provider.message_id);
    assert_eq!(redelivered.message_id, provider.message_id);

    // A genuinely repeated identical text is a second broadcast and a second provider row.
    let again = native
        .capture_incoming_timed(
            NativeIncomingSms {
                provider_message_id: Some("broadcast:c2b-2".into()),
                ..broadcast()
            },
            Some(smsc + 60_000),
            Some(smsc + 60_500),
        )
        .unwrap();
    assert!(!again.duplicate);
    let second_row = native
        .begin_sms_provider_acquisition(provider_inbox_row(
            "9",
            "+14155552671",
            "ok",
            smsc + 60_400,
            smsc + 60_000,
        ))
        .unwrap();
    let second = native
        .complete_sms_acquisition(second_row.acquisition_id)
        .unwrap();
    assert_eq!(second.message_id, again.message_id);
    assert_eq!(native.messages(provider.conversation_id).unwrap().len(), 2);
}

#[test]
fn retire_producers_rejects_invalid_ids() {
    let path = TempDatabase::new(format!("peppy-retire-{}.db", uuid::Uuid::new_v4()));
    let native = open_at(
        &path,
        &uuid::Uuid::new_v4().to_string(),
        &uuid::Uuid::new_v4().to_string(),
    );
    assert!(matches!(
        native.retire_unattempted_commands_from_producers(vec![
            uuid::Uuid::new_v4().to_string(),
            "invalid".into()
        ]),
        Err(MobileBindingsError::InvalidRequest)
    ));
}

#[test]
fn gateway_send_and_its_provider_row_are_one_message_through_the_bridge() {
    let vault_id = uuid::Uuid::new_v4().to_string();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    let root = TempRoot::new(format!("peppy-sms-c1-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
    let desktop = open_at(
        &root.join("desktop.db"),
        &vault_id,
        &uuid::Uuid::new_v4().to_string(),
    );
    let gateway = open_at(&root.join("gateway.db"), &vault_id, &gateway_id);
    for client in [&desktop, &gateway] {
        client
            .unlock(
                material.profile_json.clone(),
                material.header_json.clone(),
                "test passphrase".into(),
            )
            .unwrap();
    }
    settle_setup_capability(&desktop, &material.profile_json, "test passphrase");
    let draft = desktop.create_compose_draft(None).unwrap();
    let route = serde_json::json!({"gateway_device_id": gateway_id, "subscription_id": "sim-1"})
        .to_string();
    let saved = desktop
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            NativeComposeDraftUpdate {
                text: "running late".into(),
                recipients: vec!["+15551234567".into()],
                attachment_ids: vec![],
                route_json: Some(route),
            },
        )
        .unwrap();
    let queued = desktop
        .send_compose_draft(saved.draft_id, saved.revision)
        .unwrap();
    let _ = desktop.pending_outbox_json_batch(10).unwrap();
    let wire = desktop.pending_outbox_json().unwrap().pop().unwrap();
    desktop.ack_outbox(queued.envelope_id).unwrap();
    gateway.ingest_raw(wire.into_bytes(), "1".into()).unwrap();
    gateway.apply_pending(1).unwrap();
    let command = gateway.pending_commands().unwrap().pop().unwrap();
    let permit = gateway
        .begin_send_attempt(command.command_id.clone())
        .unwrap();
    assert_eq!(permit.state, NativePermitState::Permit);
    let sent_message = permit.command.unwrap().message;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    // The platform-written row: Peppy creator, `date` at submission, `date_sent=0`.
    let row = gateway
        .begin_sms_provider_acquisition(NativeSmsProviderAcquisitionInput {
            source: NativeSmsSource {
                source_generation: "install".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: "2".into(),
                provider_thread_id: Some("4".into()),
                broadcast_id: None,
            },
            incoming: false,
            sender_address: None,
            recipients: vec!["+15551234567".into()],
            body: "running late".into(),
            imported: false,
            sent_at_ms: Some(now + 250),
            date_sent_ms: Some(0),
            creator: Some("dev.peppy.mobile".into()),
            provider_read: None,
            source_row_fingerprint: "fp-2".into(),
        })
        .unwrap();
    assert_eq!(row.state, NativeSmsAcquisitionState::Complete);
    let captured = gateway
        .complete_sms_acquisition(row.acquisition_id)
        .unwrap();
    assert!(captured.duplicate);
    assert_eq!(captured.message_id, sent_message.message_id);
    assert_eq!(
        gateway
            .messages(sent_message.conversation_id)
            .unwrap()
            .len(),
        1
    );
}

fn open_at(path: &std::path::Path, vault_id: &str, device_id: &str) -> Arc<NativeClient> {
    open_native_client(NativeOpenConfig {
        database_path: path.to_string_lossy().into_owned(),
        vault_id: vault_id.into(),
        device_id: device_id.into(),
        database_key: vec![9; 32],
    })
    .unwrap()
}

/// Opens a SQLCipher client and captures `count` distinct SMS while locked.
fn locked_client_with_captures(
    path: &std::path::Path,
    vault_id: &str,
    device_id: &str,
    count: usize,
) -> Arc<NativeClient> {
    let client = open_at(path, vault_id, device_id);
    for index in 0..count {
        let captured = client
            .capture_incoming(NativeIncomingSms {
                conversation_id: None,
                sender_address: "+15550002222".into(),
                body: format!("locked capture {index}"),
                provider_message_id: Some(format!("locked-{index}")),
                imported: false,
            })
            .unwrap();
        assert!(!captured.duplicate);
    }
    client
}

fn envelope_id(wire: &str) -> String {
    serde_json::from_str::<serde_json::Value>(wire).unwrap()["envelope_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Acknowledges only this device's setup capability envelope (`network_records_capability`,
/// published by unlock) for fixtures whose subject is not device negotiation. Identity is the
/// authenticated kind of the sealed envelope decrypted with the fixture profile.
fn settle_setup_capability(client: &NativeClient, profile_json: &str, passphrase: &str) {
    use peppy_crypto::{
        EncryptedEnvelope, KeyProfile, KeyPurpose, decrypt, derive_purpose_key, derive_root_key,
    };

    let profile: KeyProfile = serde_json::from_str(profile_json).unwrap();
    let root = derive_root_key(passphrase, &profile).unwrap();
    let event = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
    let command = derive_purpose_key(&root, &profile, KeyPurpose::Command).unwrap();
    with_client(&client.client, |core| {
        let setup: Vec<_> = core
            .pending_outbox()?
            .into_iter()
            .filter(|envelope| {
                if envelope.key_epoch != profile.key_epoch
                    || envelope.vault_id.0 != profile.vault_id
                {
                    return false;
                }
                let key = match envelope.purpose {
                    peppy_client_core::EnvelopePurpose::Event => &event,
                    peppy_client_core::EnvelopePurpose::Command => &command,
                };
                let (nonce, ciphertext) = envelope.ciphertext.split_at(24);
                let encrypted = EncryptedEnvelope {
                    nonce: nonce.try_into().unwrap(),
                    ciphertext: ciphertext.to_vec(),
                };
                let Ok(plaintext) = decrypt(key, &envelope.aad_bytes().unwrap(), &encrypted) else {
                    return false;
                };
                serde_json::from_slice::<serde_json::Value>(&plaintext)
                    .is_ok_and(|value| value["kind"] == "network_records_capability")
            })
            .collect();
        assert!(
            setup.len() <= 1,
            "expected at most one setup capability envelope: {setup:?}"
        );
        for envelope in setup {
            core.ack_outbox(envelope.envelope_id)?;
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn bounded_outbox_batch_seals_captures_beyond_implicit_unlock_batch() {
    const CAPTURES: usize = MAX_SEAL_BATCH + 44;
    const LIMIT: u64 = 20;
    let vault_id = uuid::Uuid::new_v4().to_string();
    let root = TempRoot::new(format!("peppy-mobile-seal-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
    let unlock = |client: &NativeClient| {
        client
            .unlock(
                material.profile_json.clone(),
                material.header_json.clone(),
                "test passphrase".into(),
            )
            .unwrap();
    };

    // Locked with nothing sealed: the batch is empty and sealing is a no-op.
    let draining = locked_client_with_captures(
        &root.join("drain.db"),
        &vault_id,
        &uuid::Uuid::new_v4().to_string(),
        CAPTURES,
    );
    assert!(draining.pending_outbox_json_batch(500).unwrap().is_empty());

    // One unlock seals only the implicit batch; limit 0 stays a no-op.
    unlock(&draining);
    assert_eq!(
        draining.pending_outbox_json().unwrap().len(),
        MAX_SEAL_BATCH
    );
    assert!(draining.pending_outbox_json_batch(0).unwrap().is_empty());
    assert_eq!(
        draining.pending_outbox_json().unwrap().len(),
        MAX_SEAL_BATCH
    );
    // The capability occupies one slot of the implicit batch; the captures are counted below.
    settle_setup_capability(&draining, &material.profile_json, "test passphrase");

    // Repeated bounded batches expose every capture without another unlock.
    let mut seen = std::collections::HashMap::new();
    for _ in 0..(CAPTURES / LIMIT as usize + 10) {
        let batch = draining.pending_outbox_json_batch(LIMIT).unwrap();
        if batch.is_empty() {
            break;
        }
        assert!(batch.len() <= LIMIT as usize);
        assert_eq!(draining.pending_outbox_json_batch(LIMIT).unwrap(), batch);
        for wire in batch {
            let id = envelope_id(&wire);
            draining.ack_outbox(id.clone()).unwrap();
            assert!(seen.insert(id, wire).is_none(), "envelope exposed twice");
        }
    }
    assert_eq!(seen.len(), CAPTURES);
    assert!(draining.pending_outbox_json_batch(500).unwrap().is_empty());
    let distinct_wires: std::collections::HashSet<_> = seen.values().collect();
    assert_eq!(distinct_wires.len(), CAPTURES);

    // Sealed rows remain uploadable from a fresh, still-locked handle,
    // byte-identically, and the locked batch seals nothing further.
    let locked_path = root.join("locked.db");
    let device_id = uuid::Uuid::new_v4().to_string();
    let sealed = locked_client_with_captures(&locked_path, &vault_id, &device_id, CAPTURES);
    unlock(&sealed);
    let before = sealed.pending_outbox_json().unwrap();
    assert_eq!(before.len(), MAX_SEAL_BATCH);
    // Dropping the only handle closes the store, so the reopen has no keys.
    sealed.dispose().unwrap();
    drop(sealed);
    let reopened = open_at(&locked_path, &vault_id, &device_id);
    assert!(reopened.pending_outbox_json_batch(0).unwrap().is_empty());
    let first = reopened.pending_outbox_json_batch(500).unwrap();
    assert_eq!(first, before);
    assert_eq!(reopened.pending_outbox_json_batch(500).unwrap(), before);
    assert_eq!(reopened.pending_outbox_json().unwrap(), before);
}

#[test]
fn set_epoch_anchor_is_monotonic_and_pins_the_fingerprint() {
    let root = TempRoot::new(format!("peppy-epoch-anchor-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let client = open_native_client(NativeOpenConfig {
        database_path: root.join("anchor.db").to_string_lossy().into_owned(),
        vault_id: uuid::Uuid::new_v4().to_string(),
        device_id: uuid::Uuid::new_v4().to_string(),
        database_key: vec![7; 32],
    })
    .unwrap();
    let first = "a".repeat(64);
    let other = "b".repeat(64);

    assert!(matches!(
        client.set_epoch_anchor(0, first.clone()),
        Err(MobileBindingsError::InvalidProfile)
    ));
    client.set_epoch_anchor(2, first.clone()).unwrap();
    assert!(matches!(
        client.set_epoch_anchor(1, first.clone()),
        Err(MobileBindingsError::InvalidProfile)
    ));
    assert!(matches!(
        client.set_epoch_anchor(2, other),
        Err(MobileBindingsError::InvalidProfile)
    ));
    client.set_epoch_anchor(2, first).unwrap();
    client.set_epoch_anchor(3, "c".repeat(64)).unwrap();
}

#[test]
fn pending_command_attachment_count_uses_only_the_selected_eligible_payload() {
    let vault_id = uuid::Uuid::new_v4().to_string();
    let desktop_id = uuid::Uuid::new_v4().to_string();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    let root = TempRoot::new(format!("peppy-native-facade-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let desktop_path = root.join("desktop.db");
    let gateway_path = root.join("gateway.db");
    let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
    let open = |path: &std::path::Path, device_id: String| {
        open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id: vault_id.clone(),
            device_id,
            database_key: vec![3; 32],
        })
        .unwrap()
    };
    let desktop = open(&desktop_path, desktop_id);
    let gateway = open(&gateway_path, gateway_id.clone());
    for client in [&desktop, &gateway] {
        client
            .unlock(
                material.profile_json.clone(),
                material.header_json.clone(),
                "test passphrase".into(),
            )
            .unwrap();
    }
    settle_setup_capability(&desktop, &material.profile_json, "test passphrase");
    // The already-active verified epoch is an idempotent native cutover;
    // an unverified/unlocked higher epoch is rejected by the shared core.
    desktop.activate_verified_epoch(1).unwrap();
    assert!(matches!(
        desktop.activate_verified_epoch(2),
        Err(MobileBindingsError::InvalidProfile)
    ));

    let captured = gateway
        .capture_incoming(NativeIncomingSms {
            conversation_id: None,
            sender_address: "+15557654321".into(),
            body: "captured through native facade".into(),
            provider_message_id: Some("gateway-capture-1".into()),
            imported: false,
        })
        .unwrap();
    assert!(!captured.duplicate);

    let draft = desktop.create_compose_draft(None).unwrap();
    let route = serde_json::json!({
        "gateway_device_id": gateway_id,
        "subscription_id": "test-sim",
    })
    .to_string();
    let saved = desktop
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            NativeComposeDraftUpdate {
                text: "gateway permit smoke".into(),
                recipients: vec!["+15551234567".into()],
                attachment_ids: vec![],
                route_json: Some(route),
            },
        )
        .unwrap();
    let queued = desktop
        .send_compose_draft(saved.draft_id, saved.revision)
        .unwrap();
    assert!(desktop.pending_outbox_json_batch(0).unwrap().is_empty());
    assert_eq!(desktop.pending_outbox_json_batch(10_000).unwrap().len(), 1);
    let wire = desktop.pending_outbox_json().unwrap().pop().unwrap();
    desktop.ack_outbox(queued.envelope_id).unwrap();

    assert_eq!(
        gateway
            .ingest_raw(wire.into_bytes(), "1".into())
            .unwrap()
            .state,
        NativeIngestState::Journaled
    );
    gateway.apply_pending(1).unwrap();
    let command = gateway.pending_commands().unwrap().pop().unwrap();

    // A selected pending command must not decode unrelated ledger payloads.
    // These malformed entries also distinguish a selected-payload error from
    // an ineligible command, which must remain NotFound at the native boundary.
    let malformed_pending = uuid::Uuid::new_v4();
    let malformed_historical = uuid::Uuid::new_v4();
    let connection = rusqlite::Connection::open(&gateway_path).unwrap();
    connection
        .execute_batch(
            "PRAGMA key = \"x'0303030303030303030303030303030303030303030303030303030303030303'\"; \
             PRAGMA cipher_compatibility = 4; PRAGMA cipher_memory_security = ON; \
             PRAGMA temp_store = MEMORY; PRAGMA foreign_keys = ON; PRAGMA synchronous = FULL;",
        )
        .unwrap();
    let active_epoch: u32 = connection
        .query_row("SELECT v FROM metadata WHERE k='active_epoch'", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap()
        .parse()
        .unwrap();
    for (command_id, historical) in [(malformed_pending, false), (malformed_historical, true)] {
        connection
            .execute(
                "INSERT INTO command_ledger(command_id,key_epoch,subscription_id,payload,historical) VALUES(?,?,?,?,?)",
                rusqlite::params![
                    command_id.to_string(),
                    active_epoch,
                    "test-sim",
                    "not-json",
                    historical
                ],
            )
            .unwrap();
    }
    drop(connection);
    assert_eq!(
        gateway
            .pending_command_attachment_count(command.command_id.clone())
            .unwrap(),
        0
    );
    assert!(matches!(
        gateway.pending_command_attachment_count(malformed_pending.to_string()),
        Err(MobileBindingsError::Database)
    ));
    assert!(matches!(
        gateway.pending_command_attachment_count(malformed_historical.to_string()),
        Err(MobileBindingsError::NotFound)
    ));
    assert!(matches!(
        gateway.pending_command_attachment_count(uuid::Uuid::new_v4().to_string()),
        Err(MobileBindingsError::NotFound)
    ));
    assert!(matches!(
        gateway.pending_command_attachment_count("not-a-command-id".into()),
        Err(MobileBindingsError::InvalidRequest)
    ));
    let permit = gateway
        .begin_send_attempt(command.command_id.clone())
        .unwrap();
    assert_eq!(permit.state, NativePermitState::Permit);
    assert!(permit.command.is_some());
    assert_eq!(
        gateway
            .record_send_result(command.command_id.clone(), NativeSendResult::Sent)
            .unwrap(),
        "Sent"
    );
    assert_eq!(
        gateway
            .begin_send_attempt(command.command_id)
            .unwrap()
            .state,
        NativePermitState::AlreadyAttempted
    );
}

#[test]
fn conditional_notification_removal_keeps_a_newer_instance() {
    let vault_id = uuid::Uuid::new_v4().to_string();
    let device_id = uuid::Uuid::new_v4().to_string();
    let root = TempRoot::new(format!(
        "peppy-native-notification-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
    let client = open_at(&root.join("client.db"), &vault_id, &device_id);
    client
        .unlock(
            material.profile_json,
            material.header_json,
            "test passphrase".into(),
        )
        .unwrap();

    let capture = |instance: &str, posted_at: i64| {
        client.capture_notification(NativeNotificationCapture {
            notification_key: "notification-key".into(),
            instance: instance.into(),
            package_name: "test.package".into(),
            app_name: "Test".into(),
            title: "Title".into(),
            text: "Text".into(),
            category: None,
            posted_at,
            dismissible: true,
            mark_read_supported: false,
            app_icon_png_base64: None,
        })
    };
    assert_eq!(
        capture("instance-a", 1).unwrap(),
        NativeNotificationCaptureOutcome::Captured
    );
    assert_eq!(
        capture("instance-b", 2).unwrap(),
        NativeNotificationCaptureOutcome::Duplicate
    );

    client
        .remove_notification_if_current_instance("notification-key".into(), "instance-a".into())
        .unwrap();

    let notifications = client.notification_snapshot().unwrap().notifications;
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].target.notification_key, "notification-key");
}
