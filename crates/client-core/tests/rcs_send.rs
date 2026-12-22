use super::common::*;
use std::fs;
use std::sync::{Arc, Barrier};

fn observation(participant: &str, revision: u64) -> RcsMappingObservation {
    RcsMappingObservation {
        google_conversation_id: "conversation-local".into(),
        google_candidate_count: 1,
        participants: vec![RcsParticipantObservation {
            identity: participant.into(),
            google_participant_id: "google-peer".into(),
            identifier_type: 1,
            is_visible: true,
            is_me: false,
        }],
        conversation_type: RcsConversationType::Rcs,
        status: "eligible".into(),
        send_mode: RcsSendMode::Automatic,
        read_only: false,
        default_outgoing: true,
        selected_sim_id: "android-subscription-7".into(),
        selected_sim_own_identity: "+12025550100".into(),
        carrier_binding: NativeCarrierRouteBinding {
            carrier_route_id: "android-subscription-7".into(),
            android_subscription_id: 7,
            is_current_default_sms: true,
            own_number_raw: "+12025550100".into(),
            own_number_source: NativeOwnNumberSource::SubscriptionManagerPhoneNumber,
            route_observed_at_ms: 1_000,
            route_context_revision: 1,
            same_handset_evidence_id: "verified-handset".into(),
        },
        outgoing: NativeRcsOutgoing {
            outgoing_id: "google-outgoing".into(),
            sim_participant_id: "google-outgoing".into(),
            own_identity_raw: "+12025550100".into(),
            sim_payload: NativeRcsSimPayload {
                two: 2,
                sim_number: 7,
            },
            rcs_chats_enabled: true,
        },
        native_evidence: NativeRcsEvidence {
            lifetime: NativeRcsLifetime {
                runtime_id: "runtime".into(),
                run_generation: 1,
                link_generation: 1,
                session_generation: 1,
                context_revision: 1,
            },
            lookup_id: "lookup".into(),
            lookup_complete: true,
            google_candidate_count: 1,
            settings_revision: 1,
            settings_provenance: NativeSettingsProvenance::CurrentEvent,
            settings_observed_at_ms: 1_000,
            settings_stream_epoch: 1,
            settings_currentness: NativeSettingsCurrentness::ContinuousVerifiedFeed,
            current_settings_sims: vec![NativeRcsOutgoing {
                outgoing_id: "google-outgoing".into(),
                sim_participant_id: "google-outgoing".into(),
                own_identity_raw: "+12025550100".into(),
                sim_payload: NativeRcsSimPayload {
                    two: 2,
                    sim_number: 7,
                },
                rcs_chats_enabled: true,
            }],
            settings_validated_at_ms: 1_000,
            conversation_observed_at_ms: 1_000,
        },
        identity_region: "US".into(),
        observed_at_ms: 1_000,
        context_revision: 1,
        link_generation: 1,
        session_generation: 1,
        canonicalizer_revision: 1,
        mapping_revision: revision,
        link_state: RcsLinkState::Linked,
    }
}

fn capture_us_region(gateway: &Client, gateway_config: &ClientConfig) {
    gateway
        .capture_contact_book(
            &serde_json::json!({
                "schema_version": 1,
                "book": {
                    "id": "carrier-region",
                    "owner_device_id": gateway_config.device_id.to_string(),
                    "generation": "1",
                    "state": "active",
                    "region": "US",
                },
                "contacts": [],
            })
            .to_string(),
        )
        .unwrap();
}

fn carrier_command() -> (tempfile::TempDir, Vault, ClientConfig, Client, CommandId) {
    carrier_command_on_sim("android-subscription-7")
}

fn carrier_command_on_sim(
    subscription_id: &str,
) -> (tempfile::TempDir, Vault, ClientConfig, Client, CommandId) {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let sender_config = config(&directory, "sender", &vault);
    let gateway_config = config(&directory, "gateway", &vault);
    let sender = unlocked(&sender_config, &vault);
    let gateway = unlocked(&gateway_config, &vault);
    let captured = gateway
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "peer-local".into(),
            body: String::new(),
            provider_message_id: Some("provider-local".into()),
            imported: true,
        })
        .unwrap();
    let command = sender
        .queue_send(
            OutgoingSms {
                conversation_id: captured.conversation_id,
                recipients: vec!["peer-local".into()],
                body: String::from('\0'),
            },
            GatewayRoute::Carrier {
                gateway_device_id: gateway_config.device_id,
                subscription_id: subscription_id.into(),
            },
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&sender);
    server.sync(&gateway);
    (
        directory,
        vault,
        gateway_config,
        gateway,
        command.command_id,
    )
}

/// A received text-only MMS command on the carrier route, as a composer queues a text reply in a
/// thread whose latest message is MMS.
fn carrier_text_mms_command(
    recipients: &[&str],
) -> (tempfile::TempDir, Vault, ClientConfig, Client, CommandId) {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let sender_config = config(&directory, "sender", &vault);
    let gateway_config = config(&directory, "gateway", &vault);
    let sender = unlocked(&sender_config, &vault);
    let gateway = unlocked(&gateway_config, &vault);
    let captured = gateway
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "peer-local".into(),
            body: String::new(),
            provider_message_id: Some("provider-local".into()),
            imported: true,
        })
        .unwrap();
    let command = sender
        .queue_mms(
            OutgoingMms {
                conversation_id: captured.conversation_id,
                recipients: recipients.iter().map(|peer| (*peer).into()).collect(),
                body: "text reply".into(),
                attachment_ids: Vec::new(),
                subject: None,
            },
            GatewayRoute::Carrier {
                gateway_device_id: gateway_config.device_id,
                subscription_id: "android-subscription-7".into(),
            },
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&sender);
    server.sync(&gateway);
    (
        directory,
        vault,
        gateway_config,
        gateway,
        command.command_id,
    )
}

fn carrier_proof(command: &ReceivedCommand) -> CarrierOnlyProof {
    CarrierOnlyProof {
        conversation_id: command.message.record.conversation_id,
        recipients: command.message.recipients.clone(),
        canonical_recipient: "peer-local".into(),
        identity_region: "US".into(),
        canonicalizer_revision: 1,
        subscription_id: command.subscription_id.clone(),
        observed_at_ms: 1_000,
        link_generation: 1,
        session_generation: 1,
        context_revision: 1,
    }
}

#[test]
fn unlinked_carrier_remains_allowed() {
    let (_directory, _vault, _config, gateway, command_id) = carrier_command();
    assert!(matches!(
        gateway.begin_send_attempt_at(command_id, 1_000).unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn first_use_unlinked_lifecycle_keeps_carrier_permitted_after_reopen() {
    let (_directory, vault, config, gateway, command_id) = carrier_command();
    gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1_000,
            1_000,
        )
        .unwrap();
    drop(gateway);

    let reopened = unlocked(&config, &vault);
    assert!(matches!(
        reopened.begin_send_attempt_at(command_id, 1_000).unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn linked_unknown_carrier_is_blocked_without_an_attempt() {
    let (_directory, _vault, _config, gateway, command_id) = carrier_command();
    let mut unknown = observation("peer-local", 1);
    unknown.google_candidate_count = 0;
    assert!(matches!(
        gateway.verify_rcs_mapping(&unknown, 1_000).unwrap(),
        RcsMappingOutcome::Refused(_)
    ));
    assert_eq!(
        gateway.begin_send_attempt_at(command_id, 1_000).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
    assert_eq!(
        gateway.begin_send_attempt_at(command_id, 1_000).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
}

#[test]
fn recorded_linked_lifecycle_blocks_carrier_without_proof() {
    let (_directory, _vault, _config, gateway, command_id) = carrier_command();
    gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
        .unwrap();
    assert_eq!(
        gateway.begin_send_attempt_at(command_id, 1_000).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
}

#[test]
fn fresh_current_carrier_only_proof_permits_once_and_survives_reopen() {
    let (_directory, vault, config, gateway, command_id) = carrier_command();
    capture_us_region(&gateway, &config);
    let mut unknown = observation("peer-local", 1);
    unknown.google_candidate_count = 0;
    gateway.verify_rcs_mapping(&unknown, 1_000).unwrap();
    let command = gateway.pending_commands().unwrap().pop().unwrap();
    gateway
        .record_carrier_only_proof(&carrier_proof(&command), 1_000)
        .unwrap();
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    assert!(matches!(
        reopened.begin_send_attempt_at(command_id, 1_000).unwrap(),
        PermitDecision::Permit(_)
    ));
    assert_eq!(
        reopened.begin_send_attempt_at(command_id, 1_000).unwrap(),
        PermitDecision::AlreadyAttempted(SendState::AttemptRecorded)
    );
}

#[test]
fn stale_wrong_sim_wrong_context_and_proven_rcs_never_fall_back_to_carrier() {
    let (_directory, _vault, config, gateway, command_id) = carrier_command();
    capture_us_region(&gateway, &config);
    let mut unknown = observation("peer-local", 1);
    unknown.google_candidate_count = 0;
    gateway.verify_rcs_mapping(&unknown, 1_000).unwrap();
    let command = gateway.pending_commands().unwrap().pop().unwrap();
    let mut stale = carrier_proof(&command);
    stale.observed_at_ms = 1;
    assert!(gateway.record_carrier_only_proof(&stale, 31_001).is_err());
    let mut wrong_sim = carrier_proof(&command);
    wrong_sim.subscription_id = "other-sim".into();
    gateway
        .record_carrier_only_proof(&wrong_sim, 1_000)
        .unwrap();
    assert_eq!(
        gateway.begin_send_attempt_at(command_id, 1_000).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
    let current = carrier_proof(&command);
    gateway.record_carrier_only_proof(&current, 1_000).unwrap();
    let mut changed = unknown;
    changed.context_revision = 2;
    changed.observed_at_ms = 1_001;
    gateway.verify_rcs_mapping(&changed, 1_001).unwrap();
    assert_eq!(
        gateway.begin_send_attempt_at(command_id, 1_001).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
    let mut mapped = observation("peer-local", 2);
    mapped.context_revision = 3;
    mapped.observed_at_ms = 1_002;
    mapped.carrier_binding.route_context_revision = 3;
    mapped.native_evidence.lifetime.context_revision = 3;
    assert!(matches!(
        gateway.verify_rcs_mapping(&mapped, 1_002).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    assert_eq!(
        gateway.begin_send_attempt_at(command_id, 1_002).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
}

#[test]
fn rcs_link_command_gets_one_durable_exact_mapping_permit() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let sender_config = config(&directory, "sender", &vault);
    let gateway_config = config(&directory, "gateway", &vault);
    let sender = unlocked(&sender_config, &vault);
    let gateway = unlocked(&gateway_config, &vault);
    let captured = gateway
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "peer-local".into(),
            body: String::new(),
            provider_message_id: Some("provider-local".into()),
            imported: true,
        })
        .unwrap();
    let current_observation = observation("peer-local", 1);
    let RcsMappingOutcome::Mapped(mapping) = gateway
        .verify_rcs_mapping(&current_observation, 1_000)
        .unwrap()
    else {
        panic!("expected mapping");
    };

    let queued = sender
        .queue_send(
            OutgoingSms {
                conversation_id: captured.conversation_id,
                recipients: vec!["peer-local".into()],
                body: String::from('\0'),
            },
            GatewayRoute::RcsLink {
                gateway_device_id: gateway_config.device_id,
            },
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&sender);
    server.sync(&gateway);
    let command_id = queued.command_id;
    assert!(gateway.pending_commands().unwrap().is_empty());
    let pending = gateway.pending_automatic_commands().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].command_id, command_id);
    assert_eq!(pending[0].original_subscription_id, None);

    let permit = gateway
        .begin_rcs_send_attempt(command_id, &current_observation, 1_000)
        .unwrap();
    assert_eq!(permit.conversation_id(), captured.conversation_id);
    assert_eq!(
        permit.google_conversation_id(),
        mapping.google_conversation_id
    );
    assert_eq!(permit.mapping_revision(), mapping.mapping_revision);
    assert_eq!(permit.proof_digest(), mapping.proof.digest);
    assert_eq!(permit.target().canonical_recipient, "raw:peer-local");
    assert_eq!(permit.target().selected_sim_id, "android-subscription-7");
    assert_eq!(permit.target().outgoing.outgoing_id, "google-outgoing");
    assert_eq!(permit.target().outgoing.sim_payload.two, 2);
    assert_eq!(permit.target().outgoing.sim_payload.sim_number, 7);
    assert_eq!(permit.target().carrier_binding.android_subscription_id, 7);
    assert_ne!(
        permit.target().selected_sim_id,
        permit.target().outgoing.outgoing_id
    );
    assert_eq!(
        permit.target().participants[0].google_participant_id,
        "google-peer"
    );
    assert_eq!(
        permit.target().peppy_conversation_id,
        captured.conversation_id.to_string()
    );
    assert_eq!(permit.target().conversation_type, RcsConversationType::Rcs);
    assert_eq!(permit.target().status, "eligible");
    assert_eq!(permit.target().send_mode, RcsSendMode::Automatic);
    assert!(!permit.target().read_only);
    let projection = permit.native_commit_projection();
    assert_eq!(projection.proof_version, permit.target().proof_version);
    let serialized = serde_json::to_value(projection).unwrap();
    assert_eq!(
        serialized["target"]["peppy_conversation_id"],
        captured.conversation_id.to_string()
    );
    assert_eq!(serialized["target"]["conversation_type"], "Rcs");
    assert_eq!(serialized["target"]["status"], "eligible");
    assert_eq!(serialized["target"]["send_mode"], "Automatic");
    assert_eq!(serialized["target"]["read_only"], false);
    assert!(
        serialized.get("reply_to_google_message_id").is_none(),
        "a send that is not a reply keeps the commit JSON unchanged"
    );
    let mut replying = serialized.clone();
    replying["reply_to_google_message_id"] = "google-target".into();
    let replying: peppy_client_core::NativeRcsCommitProjection =
        serde_json::from_value(replying).unwrap();
    assert_eq!(
        replying.reply_to_google_message_id.as_deref(),
        Some("google-target")
    );
    assert!(uuid::Uuid::parse_str(permit.tmp_id()).is_ok());
    assert_eq!(
        gateway
            .begin_rcs_send_attempt(command_id, &current_observation, 1_000)
            .unwrap_err(),
        Error::AlreadyAttempted(SendState::AttemptRecorded)
    );
    assert_eq!(
        gateway.begin_send_attempt(command_id).unwrap(),
        PermitDecision::AlreadyAttempted(SendState::AttemptRecorded)
    );
    assert_eq!(attempt_count(&gateway_config, command_id), 1);
    drop(gateway);
    let reopened = unlocked(&gateway_config, &vault);
    assert_eq!(
        reopened
            .begin_rcs_send_attempt(command_id, &current_observation, 1_000)
            .unwrap_err(),
        Error::AlreadyAttempted(SendState::OutcomeUnknown)
    );
    reopened
        .record_rcs_transport_ack(command_id, 1_001, "transport_ack")
        .unwrap();
    assert_eq!(
        reopened
            .reconcile_rcs_tmp_id(permit.tmp_id(), permit.google_conversation_id(), None)
            .unwrap(),
        Some(SendState::OutcomeUnknown)
    );
}

#[test]
fn automatic_admission_upgrades_a_legacy_carrier_command_only_with_an_exact_mapping() {
    let (_directory, _vault, _config, gateway, command_id) = carrier_command();
    let current = observation("peer-local", 1);
    assert!(matches!(
        gateway.verify_rcs_mapping(&current, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));

    let AutomaticPermitDecision::Rcs(permit) = gateway
        .begin_automatic_send_attempt(command_id, Some(&current), 1_000)
        .unwrap()
    else {
        panic!("expected an RCS permit");
    };
    assert!(uuid::Uuid::parse_str(permit.tmp_id()).is_ok());
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, Some(&current), 1_001)
            .unwrap(),
        AutomaticPermitDecision::AlreadyAttempted(SendState::AttemptRecorded)
    );
}

#[test]
fn automatic_admission_invalidates_carrier_proof_for_same_context_contradictions() {
    let (_directory, vault, config, gateway, command_id) = carrier_command();
    capture_us_region(&gateway, &config);
    let mut unknown = observation("peer-local", 1);
    unknown.google_candidate_count = 0;
    gateway.verify_rcs_mapping(&unknown, 1_000).unwrap();
    let command = gateway.pending_commands().unwrap().pop().unwrap();
    gateway
        .record_carrier_only_proof(&carrier_proof(&command), 1_000)
        .unwrap();
    let contradictory = observation("different-peer-local", 1);

    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, Some(&contradictory), 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::MappingUnproven)
    );
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, None, 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
    drop(gateway);
    assert_eq!(
        unlocked(&config, &vault)
            .begin_automatic_send_attempt(command_id, None, 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
}

#[test]
fn automatic_admission_rejects_a_valid_mapping_on_a_different_command_sim() {
    let (_directory, _vault, config, gateway, command_id) =
        carrier_command_on_sim("android-subscription-8");
    let current = observation("peer-local", 1);
    assert!(matches!(
        gateway.verify_rcs_mapping(&current, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, Some(&current), 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::MappingUnproven)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
    assert_eq!(rcs_ledger_count(&config, command_id), 0);

    let (_directory, _vault, config, gateway, command_id) = carrier_command();
    let current = observation("peer-local", 1);
    assert!(matches!(
        gateway.verify_rcs_mapping(&current, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    assert!(matches!(
        gateway
            .begin_automatic_send_attempt(command_id, Some(&current), 1_000)
            .unwrap(),
        AutomaticPermitDecision::Rcs(_)
    ));
    assert_eq!(attempt_count(&config, command_id), 1);
    assert_eq!(rcs_ledger_count(&config, command_id), 1);
}

fn encrypted_connection(config: &ClientConfig) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(&config.database_path).unwrap();
    connection
        .execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
    connection
}

fn attachment_response(
    operation: &PendingAttachmentUseOperation,
    state: AttachmentUseState,
) -> AttachmentUseResponse {
    AttachmentUseResponse {
        use_id: operation.use_id,
        attachment_id: operation.attachment_id,
        device_id: operation.device_id,
        kind: operation.kind,
        state,
    }
}

fn carrier_mms_command(
    retention_enabled: bool,
) -> (
    tempfile::TempDir,
    Vault,
    ClientConfig,
    Client,
    Client,
    CommandId,
    AttachmentInfo,
    ConversationId,
) {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let sender_config = config(&directory, "sender-media", &vault);
    let gateway_config = config(&directory, "gateway-media", &vault);
    let sender = unlocked(&sender_config, &vault);
    let gateway = unlocked(&gateway_config, &vault);
    gateway
        .configure_attachment_retention_protocol(retention_enabled)
        .unwrap();
    let captured = gateway
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "peer-local".into(),
            body: String::new(),
            provider_message_id: Some("provider-media-local".into()),
            imported: true,
        })
        .unwrap();
    let source = directory.path().join("automatic-media.txt");
    fs::write(&source, b"automatic media").unwrap();
    let attachment = sender
        .prepare_attachment(&source, "text/plain", "automatic-media.txt")
        .unwrap();
    let sender_use = sender
        .begin_attachment_retention_use(attachment.attachment_id, AttachmentUseKind::PendingSend)
        .unwrap();
    let queued = sender
        .queue_mms(
            OutgoingMms {
                conversation_id: captured.conversation_id,
                recipients: vec!["peer-local".into()],
                body: "media".into(),
                attachment_ids: vec![attachment.attachment_id],
                subject: None,
            },
            GatewayRoute::Carrier {
                gateway_device_id: gateway_config.device_id,
                subscription_id: "sim-local".into(),
            },
        )
        .unwrap();
    sender
        .mark_attachment_uploaded(attachment.attachment_id, &uuid::Uuid::new_v4().to_string())
        .unwrap();
    sender
        .apply_attachment_retention_response(&attachment_response(
            &sender_use,
            AttachmentUseState::Registered,
        ))
        .unwrap();
    let mut server = Server::default();
    server.upload(&sender);
    server.sync(&gateway);
    (
        directory,
        vault,
        gateway_config,
        sender,
        gateway,
        queued.command_id,
        attachment,
        captured.conversation_id,
    )
}

fn record_media_carrier_proof(
    gateway: &Client,
    gateway_config: &ClientConfig,
    conversation_id: ConversationId,
) {
    capture_us_region(gateway, gateway_config);
    let mut unknown = observation("peer-local", 1);
    unknown.google_candidate_count = 0;
    gateway.verify_rcs_mapping(&unknown, 1_000).unwrap();
    gateway
        .record_carrier_only_proof(
            &CarrierOnlyProof {
                conversation_id,
                recipients: vec!["peer-local".into()],
                canonical_recipient: "peer-local".into(),
                identity_region: "US".into(),
                canonicalizer_revision: 1,
                subscription_id: "sim-local".into(),
                observed_at_ms: 1_000,
                link_generation: 1,
                session_generation: 1,
                context_revision: 1,
            },
            1_000,
        )
        .unwrap();
}

fn attempt_count(config: &ClientConfig, command_id: CommandId) -> i64 {
    encrypted_connection(config)
        .query_row(
            "SELECT COUNT(*) FROM attempts WHERE command_id=?",
            [command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

fn rcs_ledger_count(config: &ClientConfig, command_id: CommandId) -> i64 {
    encrypted_connection(config)
        .query_row(
            "SELECT COUNT(*) FROM rcs_send_ledger WHERE command_id=?",
            [command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

fn rcs_command(
    recipient: &str,
) -> (
    tempfile::TempDir,
    Vault,
    ClientConfig,
    Client,
    CommandId,
    RcsMappingObservation,
) {
    rcs_command_with_body(recipient, String::from('\0'))
}

fn rcs_command_with_body(
    recipient: &str,
    body: String,
) -> (
    tempfile::TempDir,
    Vault,
    ClientConfig,
    Client,
    CommandId,
    RcsMappingObservation,
) {
    rcs_command_for_peer_with_body("peer-local", recipient, body)
}

fn rcs_command_for_peer(
    recipient: &str,
) -> (
    tempfile::TempDir,
    Vault,
    ClientConfig,
    Client,
    CommandId,
    RcsMappingObservation,
) {
    rcs_command_for_peer_with_body(recipient, recipient, String::from('\0'))
}

fn rcs_command_for_peer_with_body(
    peer: &str,
    recipient: &str,
    body: String,
) -> (
    tempfile::TempDir,
    Vault,
    ClientConfig,
    Client,
    CommandId,
    RcsMappingObservation,
) {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let sender_config = config(&directory, "sender-rcs", &vault);
    let gateway_config = config(&directory, "gateway-rcs", &vault);
    let sender = unlocked(&sender_config, &vault);
    let gateway = unlocked(&gateway_config, &vault);
    let captured = gateway
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: peer.into(),
            body: String::new(),
            provider_message_id: Some("provider-rcs-local".into()),
            imported: true,
        })
        .unwrap();
    let current_observation = observation(peer, 1);
    assert!(matches!(
        gateway
            .verify_rcs_mapping(&current_observation, 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    let queued = sender
        .queue_send(
            OutgoingSms {
                conversation_id: captured.conversation_id,
                recipients: vec![recipient.into()],
                body,
            },
            GatewayRoute::RcsLink {
                gateway_device_id: gateway_config.device_id,
            },
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&sender);
    server.sync(&gateway);
    (
        directory,
        vault,
        gateway_config,
        gateway,
        queued.command_id,
        current_observation,
    )
}

#[path = "rcs_native_handoff.rs"]
mod native_handoff;

#[test]
fn terminal_lifecycle_states_refuse_every_rcs_permit_entry_point() {
    for state in [
        RcsCapabilityState::Unlinked,
        RcsCapabilityState::SignedOut,
        RcsCapabilityState::NeedsRelink,
    ] {
        let (_directory, _vault, _config, gateway, command_id, observation) =
            rcs_command("peer-local");
        let preparation = gateway.prepare_native_rcs_send(command_id, 1_000).unwrap();
        gateway
            .record_rcs_link_lifecycle(state, false, false, false, 1_001, 1_001)
            .unwrap();

        assert!(
            gateway
                .begin_rcs_send_attempt(command_id, &observation, 1_001)
                .is_err()
        );
        assert!(gateway.prepare_native_rcs_send(command_id, 1_001).is_err());
        assert!(
            gateway
                .begin_native_rcs_send(preparation, &observation, 1_001)
                .is_err()
        );
        assert_eq!(
            gateway
                .begin_automatic_send_attempt(command_id, Some(&observation), 1_001)
                .unwrap(),
            AutomaticPermitDecision::Blocked(PermitBlock::MappingUnproven)
        );

        let (_directory, _vault, _config, gateway, command_id, observation) =
            rcs_command("peer-local");
        let permit = gateway
            .begin_rcs_send_attempt(command_id, &observation, 1_000)
            .unwrap();
        gateway
            .record_native_rcs_pre_effect_refusal(
                command_id,
                permit.tmp_id(),
                permit.google_conversation_id(),
                false,
                1_000,
            )
            .unwrap();
        gateway
            .record_rcs_link_lifecycle(state, false, false, false, 1_001, 1_001)
            .unwrap();
        assert!(
            gateway
                .retry_rcs_failed_before_submission(command_id, &observation, 1_001)
                .is_err()
        );
    }
}

#[test]
fn current_lookup_withdrawal_revokes_strict_authority_across_reopen() {
    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    let conversation_id = command_conversation(&gateway);
    let mut withdrawn = current.clone();
    withdrawn.native_evidence.lookup_complete = false;
    withdrawn.native_evidence.google_candidate_count = 2;

    assert!(
        gateway
            .begin_rcs_send_attempt(command_id, &withdrawn, 1_000)
            .is_err()
    );
    assert_eq!(attempt_count(&config, command_id), 0);
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    assert!(reopened.rcs_mapping(conversation_id).unwrap().is_none());
    assert!(
        reopened
            .begin_rcs_send_attempt(command_id, &current, 1_000)
            .is_err()
    );
    assert_eq!(attempt_count(&config, command_id), 0);

    let fresh = fresh_reobservation(current);
    assert!(matches!(
        reopened.verify_rcs_mapping(&fresh, 1_001).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
}

fn fresh_reobservation(mut observation: RcsMappingObservation) -> RcsMappingObservation {
    observation.mapping_revision += 1;
    observation.observed_at_ms = 1_001;
    observation.native_evidence.settings_validated_at_ms = 1_001;
    observation.native_evidence.conversation_observed_at_ms = 1_001;
    observation.carrier_binding.route_observed_at_ms = 1_001;
    observation
}

fn command_conversation(gateway: &Client) -> ConversationId {
    gateway.pending_automatic_commands().unwrap()[0]
        .message
        .record
        .conversation_id
}

#[test]
fn strict_admission_refuses_same_revision_payload_contradictions() {
    let (_directory, vault, config, gateway, command_id, mut current) = rcs_command("peer-local");
    let conversation_id = command_conversation(&gateway);
    current.outgoing.sim_payload.two += 1;

    assert!(
        gateway
            .begin_rcs_send_attempt(command_id, &current, 1_000)
            .is_err()
    );
    assert!(gateway.rcs_mapping(conversation_id).unwrap().is_none());
    assert_eq!(attempt_count(&config, command_id), 0);
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    assert!(reopened.rcs_mapping(conversation_id).unwrap().is_none());
    assert_eq!(attempt_count(&config, command_id), 0);
}

#[test]
fn contradictory_admission_revokes_mapping_durably_without_creating_permits() {
    let (_directory, vault, config, gateway, command_id, mut current) = rcs_command("peer-local");
    let conversation_id = command_conversation(&gateway);
    current.outgoing.sim_payload.two += 1;
    assert!(
        gateway
            .begin_rcs_send_attempt(command_id, &current, 1_000)
            .is_err()
    );
    assert_eq!(attempt_count(&config, command_id), 0);
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    assert!(reopened.rcs_mapping(conversation_id).unwrap().is_none());
    assert_eq!(attempt_count(&config, command_id), 0);

    let (_directory, vault, config, gateway, command_id, mut current) = rcs_command("peer-local");
    let conversation_id = command_conversation(&gateway);
    current.outgoing.sim_payload.two += 1;
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, Some(&current), 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::MappingUnproven)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    assert!(reopened.rcs_mapping(conversation_id).unwrap().is_none());
    assert_eq!(attempt_count(&config, command_id), 0);

    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    let conversation_id = command_conversation(&gateway);
    let initial = gateway
        .begin_rcs_send_attempt(command_id, &current, 1_000)
        .unwrap();
    gateway
        .record_send_result(command_id, SendResult::FailedBeforeSubmission)
        .unwrap();
    let mut contradictory = current;
    contradictory.outgoing.sim_payload.two += 1;
    assert!(
        gateway
            .retry_rcs_failed_before_submission(command_id, &contradictory, 1_001)
            .is_err()
    );
    assert_eq!(attempt_count(&config, command_id), 1);
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    assert!(reopened.rcs_mapping(conversation_id).unwrap().is_none());
    let persisted_tmp_id: String = encrypted_connection(&config)
        .query_row(
            "SELECT tmp_id FROM rcs_send_ledger WHERE command_id=?",
            [command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(persisted_tmp_id, initial.tmp_id());
    assert_eq!(attempt_count(&config, command_id), 1);
}

#[test]
fn strict_admission_refuses_mismatched_or_duplicate_google_sim_joins() {
    for mutation in 0..5 {
        let (_directory, _vault, _config, gateway, command_id, mut current) =
            rcs_command("peer-local");
        if mutation == 0 {
            current.outgoing.outgoing_id = "conversation-outgoing".into();
            current.native_evidence.current_settings_sims[0].outgoing_id =
                "conversation-outgoing".into();
        } else {
            let mut duplicate = current.native_evidence.current_settings_sims[0].clone();
            match mutation {
                1 => duplicate.sim_payload.two += 1,
                2 => duplicate.own_identity_raw = "+12025550101".into(),
                3 => duplicate.rcs_chats_enabled = false,
                4 => {
                    duplicate.sim_payload.sim_number += 1;
                    duplicate.own_identity_raw = "+12025550101".into();
                    duplicate.rcs_chats_enabled = false;
                }
                _ => unreachable!(),
            }
            current
                .native_evidence
                .current_settings_sims
                .push(duplicate);
        }

        assert!(
            gateway
                .begin_rcs_send_attempt(command_id, &current, 1_000)
                .is_err()
        );
    }
}

#[test]
fn duplicate_sim_join_withdrawal_revokes_automatic_authority_across_reopen() {
    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    let conversation_id = command_conversation(&gateway);
    let mut withdrawn = current.clone();
    let mut duplicate = withdrawn.native_evidence.current_settings_sims[0].clone();
    duplicate.sim_payload.sim_number += 1;
    duplicate.own_identity_raw = "+12025550101".into();
    duplicate.rcs_chats_enabled = false;
    withdrawn
        .native_evidence
        .current_settings_sims
        .push(duplicate);

    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, Some(&withdrawn), 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::MappingUnproven)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
    assert_eq!(rcs_ledger_count(&config, command_id), 0);
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    assert!(reopened.rcs_mapping(conversation_id).unwrap().is_none());
    assert_eq!(
        reopened
            .begin_automatic_send_attempt(command_id, Some(&current), 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::MappingUnproven)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
}

#[test]
fn duplicate_sim_join_withdrawal_preserves_failed_retry_state_until_reverified() {
    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    let conversation_id = command_conversation(&gateway);
    let first = gateway
        .begin_rcs_send_attempt(command_id, &current, 1_000)
        .unwrap();
    let tmp_id = first.tmp_id().to_owned();
    gateway
        .record_send_result(command_id, SendResult::FailedBeforeSubmission)
        .unwrap();
    let mut withdrawn = current.clone();
    let mut duplicate = withdrawn.native_evidence.current_settings_sims[0].clone();
    duplicate.sim_payload.two += 1;
    withdrawn
        .native_evidence
        .current_settings_sims
        .push(duplicate);

    assert!(
        gateway
            .retry_rcs_failed_before_submission(command_id, &withdrawn, 1_001)
            .is_err()
    );
    assert_eq!(attempt_count(&config, command_id), 1);
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    assert!(reopened.rcs_mapping(conversation_id).unwrap().is_none());
    assert!(
        reopened
            .retry_rcs_failed_before_submission(command_id, &current, 1_001)
            .is_err()
    );
    assert_eq!(attempt_count(&config, command_id), 1);
    assert_eq!(
        encrypted_connection(&config)
            .query_row(
                "SELECT tmp_id FROM rcs_send_ledger WHERE command_id=?",
                [command_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        tmp_id
    );

    let fresh = fresh_reobservation(current);
    assert!(matches!(
        reopened.verify_rcs_mapping(&fresh, 1_001).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    let retry = reopened
        .retry_rcs_failed_before_submission(command_id, &fresh, 1_001)
        .unwrap();
    assert_eq!(retry.tmp_id(), tmp_id);
}

#[test]
fn actual_google_and_os_target_mutations_all_refuse_strict_admission() {
    for mutation in 0..6 {
        let (_directory, _vault, _config, gateway, command_id, mut current) =
            rcs_command("peer-local");
        match mutation {
            0 => current.native_evidence.current_settings_sims[0].outgoing_id = "changed".into(),
            1 => {
                current.native_evidence.current_settings_sims[0].sim_participant_id =
                    "changed".into()
            }
            2 => current.participants[0].identifier_type += 1,
            3 => current.participants[0].is_visible = false,
            4 => current.participants[0].is_me = true,
            5 => current.carrier_binding.own_number_raw = "+12025550101".into(),
            _ => unreachable!(),
        }
        assert!(
            gateway
                .begin_rcs_send_attempt(command_id, &current, 1_000)
                .is_err()
        );
    }
}

#[test]
fn legacy_retry_identity_never_silently_upgrades() {
    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    gateway
        .begin_rcs_send_attempt(command_id, &current, 1_000)
        .unwrap();
    gateway
        .record_send_result(command_id, SendResult::FailedBeforeSubmission)
        .unwrap();
    drop(gateway);
    let connection = encrypted_connection(&config);
    let key: String = connection
        .query_row(
            "SELECT k FROM metadata WHERE k LIKE 'rcs_target_identity_v1/%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    connection
        .execute(
            "UPDATE metadata SET v=? WHERE k=?",
            [
                r#"{"version":1,"google_conversation_id":"conversation-local"}"#,
                &key,
            ],
        )
        .unwrap();
    drop(connection);
    let gateway = unlocked(&config, &vault);

    assert!(
        gateway
            .retry_rcs_failed_before_submission(command_id, &current, 1_001)
            .is_err()
    );
}

#[test]
fn rcs_retry_is_refused_after_restore_guard_is_recorded() {
    let (_directory, _vault, _config, gateway, command_id, current) = rcs_command("peer-local");
    gateway
        .begin_rcs_send_attempt(command_id, &current, 1_000)
        .unwrap();
    gateway
        .record_send_result(command_id, SendResult::FailedBeforeSubmission)
        .unwrap();
    gateway.mark_restored_gateway().unwrap();

    assert_invalid_request(gateway.retry_rcs_failed_before_submission(command_id, &current, 1_001));
}

#[test]
fn rcs_retry_is_refused_after_a_newer_epoch_is_activated() {
    let (_directory, vault, _config, gateway, command_id, current) = rcs_command("peer-local");
    gateway
        .begin_rcs_send_attempt(command_id, &current, 1_000)
        .unwrap();
    gateway
        .record_send_result(command_id, SendResult::FailedBeforeSubmission)
        .unwrap();
    let epoch_two = Vault::epoch(vault.id, 2);
    gateway
        .unlock(&epoch_two.profile, &epoch_two.header, PASSPHRASE)
        .unwrap();
    gateway.activate_epoch(2).unwrap();

    assert!(
        gateway
            .retry_rcs_failed_before_submission(command_id, &current, 1_001)
            .is_err()
    );
}

#[test]
fn rcs_retry_is_refused_when_the_received_command_is_historical() {
    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    gateway
        .begin_rcs_send_attempt(command_id, &current, 1_000)
        .unwrap();
    gateway
        .record_send_result(command_id, SendResult::FailedBeforeSubmission)
        .unwrap();
    drop(gateway);
    let connection = encrypted_connection(&config);
    connection
        .execute(
            "UPDATE command_ledger SET historical=1 WHERE command_id=?",
            [command_id.to_string()],
        )
        .unwrap();
    drop(connection);
    let gateway = unlocked(&config, &vault);

    assert!(
        gateway
            .retry_rcs_failed_before_submission(command_id, &current, 1_001)
            .is_err()
    );
}

#[test]
fn rcs_initial_permit_binds_the_command_recipient_to_the_mapping_participant() {
    let (_directory, _vault, _config, gateway, command_id, current) =
        rcs_command("different-peer-local");

    assert!(
        gateway
            .begin_rcs_send_attempt(command_id, &current, 1_000)
            .is_err()
    );
}

#[test]
fn rcs_retry_rechecks_the_command_recipient_against_the_mapping_participant() {
    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    gateway
        .begin_rcs_send_attempt(command_id, &current, 1_000)
        .unwrap();
    gateway
        .record_send_result(command_id, SendResult::FailedBeforeSubmission)
        .unwrap();
    drop(gateway);
    let connection = encrypted_connection(&config);
    let payload: String = connection
        .query_row(
            "SELECT payload FROM command_ledger WHERE command_id=?",
            [command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let mut payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
    payload["recipients"] = serde_json::json!(["different-peer-local"]);
    connection
        .execute(
            "UPDATE command_ledger SET payload=? WHERE command_id=?",
            [payload.to_string(), command_id.to_string()],
        )
        .unwrap();
    drop(connection);
    let gateway = unlocked(&config, &vault);

    assert!(
        gateway
            .retry_rcs_failed_before_submission(command_id, &current, 1_001)
            .is_err()
    );
}

#[test]
fn rcs_retry_accepts_a_fresh_same_target_proof_after_the_old_proof_expires() {
    let (_directory, _vault, _config, gateway, command_id, current) = rcs_command("peer-local");
    let first = gateway
        .begin_rcs_send_attempt(command_id, &current, 1_000)
        .unwrap();
    gateway
        .record_send_result(command_id, SendResult::FailedBeforeSubmission)
        .unwrap();
    let mut refreshed = current;
    refreshed.mapping_revision = 2;
    refreshed.context_revision = 2;
    refreshed.observed_at_ms = 31_001;
    refreshed.carrier_binding.route_context_revision = 2;
    refreshed.carrier_binding.route_observed_at_ms = 31_001;
    refreshed.native_evidence.lifetime.context_revision = 2;
    refreshed.native_evidence.settings_validated_at_ms = 31_001;
    refreshed.native_evidence.conversation_observed_at_ms = 31_001;
    gateway.verify_rcs_mapping(&refreshed, 31_001).unwrap();

    let retry = gateway
        .retry_rcs_failed_before_submission(command_id, &refreshed, 31_001)
        .unwrap();
    assert_eq!(retry.command_id(), first.command_id());
    assert_eq!(retry.tmp_id(), first.tmp_id());
    assert_eq!(retry.mapping_revision(), 2);
}

#[test]
fn rcs_retry_refuses_changed_sim_or_link_session() {
    for changed_session in [false, true] {
        let (_directory, _vault, _config, gateway, command_id, current) = rcs_command("peer-local");
        gateway
            .begin_rcs_send_attempt(command_id, &current, 1_000)
            .unwrap();
        gateway
            .record_send_result(command_id, SendResult::FailedBeforeSubmission)
            .unwrap();
        let mut changed = current;
        changed.mapping_revision = 2;
        changed.context_revision = 2;
        changed.observed_at_ms = 1_001;
        changed.carrier_binding.route_context_revision = 2;
        changed.native_evidence.lifetime.context_revision = 2;
        changed.native_evidence.settings_validated_at_ms = 1_001;
        changed.native_evidence.conversation_observed_at_ms = 1_001;
        if changed_session {
            changed.session_generation = 2;
            changed.native_evidence.lifetime.session_generation = 2;
        } else {
            changed.selected_sim_id = "android-subscription-8".into();
            changed.carrier_binding.carrier_route_id = "android-subscription-8".into();
            changed.carrier_binding.android_subscription_id = 8;
        }
        assert!(matches!(
            gateway.verify_rcs_mapping(&changed, 1_001),
            Ok(RcsMappingOutcome::Mapped(_))
        ));
        assert!(
            gateway
                .retry_rcs_failed_before_submission(command_id, &changed, 1_001)
                .is_err()
        );
    }
}

#[test]
fn explicit_unknown_resend_becomes_received_after_server_echo() {
    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    let original = gateway
        .begin_rcs_send_attempt(command_id, &current, 1_000)
        .unwrap();
    drop(gateway);
    let gateway = unlocked(&config, &vault);
    let queued = gateway.resend_rcs_outcome_unknown(command_id).unwrap();
    assert_ne!(queued.command_id, command_id);
    assert_eq!(
        gateway
            .reconcile_rcs_tmp_id(original.tmp_id(), original.google_conversation_id(), None)
            .unwrap(),
        Some(SendState::OutcomeUnknown)
    );
    let connection = encrypted_connection(&config);
    let (tmp_id, retry_of): (String, String) = connection
        .query_row(
            "SELECT tmp_id,retry_of_command_id FROM rcs_send_ledger WHERE command_id=?",
            [queued.command_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_ne!(tmp_id, original.tmp_id());
    assert_eq!(retry_of, command_id.to_string());

    let mut server = Server::default();
    server.upload(&gateway);
    let echo = server
        .log
        .iter()
        .find(|envelope| envelope.command_id == Some(queued.command_id))
        .unwrap();
    let cursor = Cursor(gateway.receive_cursor().unwrap().0 + 1);
    assert_eq!(
        gateway.ingest(echo, cursor).unwrap(),
        IngestResult::Journaled
    );
    assert_eq!(gateway.apply_pending(100).unwrap().applied, 1);
    assert_eq!(
        gateway
            .reconcile_rcs_tmp_id(original.tmp_id(), original.google_conversation_id(), None)
            .unwrap(),
        Some(SendState::OutcomeUnknown)
    );
    gateway
        .begin_rcs_send_attempt(queued.command_id, &current, 1_000)
        .unwrap();
    assert_eq!(
        gateway.ingest(echo, cursor).unwrap(),
        IngestResult::Duplicate
    );
    assert_eq!(gateway.apply_pending(100).unwrap().applied, 0);
    assert_eq!(
        gateway
            .begin_rcs_send_attempt(queued.command_id, &current, 1_000)
            .unwrap_err(),
        Error::AlreadyAttempted(SendState::AttemptRecorded)
    );
}

#[test]
fn carrier_proof_rejects_future_extreme_overflow_and_expired_times() {
    let (_directory, _vault, _config, gateway, _command_id) = carrier_command();
    let mut unknown = observation("peer-local", 1);
    unknown.google_candidate_count = 0;
    gateway.verify_rcs_mapping(&unknown, 1_000).unwrap();
    let command = gateway.pending_commands().unwrap().pop().unwrap();
    let mut proof = carrier_proof(&command);

    proof.observed_at_ms = 1_001;
    assert!(gateway.record_carrier_only_proof(&proof, 1_000).is_err());
    proof.observed_at_ms = i64::MIN;
    assert!(gateway.record_carrier_only_proof(&proof, 0).is_err());
    proof.observed_at_ms = i64::MAX;
    assert!(gateway.record_carrier_only_proof(&proof, i64::MAX).is_err());
    proof.observed_at_ms = 1_000;
    assert!(gateway.record_carrier_only_proof(&proof, 31_001).is_err());
}

#[test]
fn clock_rollback_invalidates_carrier_proof_until_a_new_lookup_is_recorded() {
    let (_directory, vault, config, gateway, command_id) = carrier_command();
    capture_us_region(&gateway, &config);
    let mut unknown = observation("peer-local", 1);
    unknown.google_candidate_count = 0;
    gateway.verify_rcs_mapping(&unknown, 1_000).unwrap();
    let command = gateway.pending_commands().unwrap().pop().unwrap();
    let mut proof = carrier_proof(&command);
    gateway.record_carrier_only_proof(&proof, 1_000).unwrap();
    assert_eq!(
        gateway.begin_send_attempt_at(command_id, 999).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
    assert_eq!(
        gateway.begin_send_attempt_at(command_id, 1_001).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );

    drop(gateway);
    let gateway = unlocked(&config, &vault);
    assert_eq!(
        gateway.begin_send_attempt_at(command_id, 1_001).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );

    proof.observed_at_ms = 999;
    gateway.record_carrier_only_proof(&proof, 999).unwrap();
    assert!(matches!(
        gateway.begin_send_attempt_at(command_id, 999).unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn explicit_unlink_restores_carrier_even_after_invalidating_a_historical_rcs_mapping() {
    let (_directory, vault, config, gateway, command_id) = carrier_command();
    let mut linked = observation("peer-local", 1);
    linked.google_candidate_count = 0;
    gateway.verify_rcs_mapping(&linked, 1_000).unwrap();
    assert_eq!(
        gateway.begin_send_attempt_at(command_id, 1_000).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
    let mut unlinked = linked;
    unlinked.context_revision = 2;
    unlinked.mapping_revision = 2;
    unlinked.observed_at_ms = 1_001;
    unlinked.link_state = RcsLinkState::Unlinked;
    gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1_001,
            1_001,
        )
        .unwrap();
    gateway.update_rcs_context(&unlinked, 1_001).unwrap();
    drop(gateway);
    let gateway = unlocked(&config, &vault);
    assert!(matches!(
        gateway.begin_send_attempt_at(command_id, 1_001).unwrap(),
        PermitDecision::Permit(_)
    ));

    let (_directory, vault, config, gateway, command_id) = carrier_command();
    let conversation_id = gateway
        .pending_commands()
        .unwrap()
        .pop()
        .unwrap()
        .message
        .record
        .conversation_id;
    gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
        .unwrap();
    let mapped = observation("peer-local", 1);
    gateway.verify_rcs_mapping(&mapped, 1_000).unwrap();
    gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1_001,
            1_001,
        )
        .unwrap();
    assert!(gateway.rcs_mapping(conversation_id).unwrap().is_none());
    let mut unlinked = mapped;
    unlinked.context_revision = 2;
    unlinked.mapping_revision = 2;
    unlinked.observed_at_ms = 1_001;
    unlinked.link_state = RcsLinkState::Unlinked;
    gateway.update_rcs_context(&unlinked, 1_001).unwrap();
    drop(gateway);
    let gateway = unlocked(&config, &vault);
    assert!(matches!(
        gateway.begin_send_attempt_at(command_id, 1_001).unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn durable_explicit_unlink_completion_restores_carrier_idempotently_without_rcs_authority() {
    let (_directory, vault, config, gateway, command_id) = carrier_command();
    let conversation_id = gateway
        .pending_commands()
        .unwrap()
        .pop()
        .unwrap()
        .message
        .record
        .conversation_id;
    gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
        .unwrap();
    let mapped = observation("peer-local", 1);
    gateway.verify_rcs_mapping(&mapped, 1_000).unwrap();
    gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1_001,
            1_001,
        )
        .unwrap();
    gateway
        .record_rcs_explicit_unlink_completed(1_001, 1_001)
        .unwrap();
    gateway
        .record_rcs_explicit_unlink_completed(1_001, 1_001)
        .unwrap();
    assert!(gateway.rcs_mapping(conversation_id).unwrap().is_none());
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    assert!(matches!(
        reopened.begin_send_attempt_at(command_id, 1_001).unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn lifecycle_only_explicit_unlink_completion_restores_both_carrier_entry_points_after_reopen() {
    for automatic in [false, true] {
        let (_directory, vault, config, gateway, command_id) = carrier_command();
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
            .unwrap();
        gateway
            .record_rcs_link_lifecycle(
                RcsCapabilityState::Unlinked,
                false,
                false,
                false,
                1_001,
                1_001,
            )
            .unwrap();
        gateway
            .record_rcs_explicit_unlink_completed(1_001, 1_001)
            .unwrap();
        drop(gateway);

        let reopened = unlocked(&config, &vault);
        if automatic {
            assert!(matches!(
                reopened
                    .begin_automatic_send_attempt(command_id, None, 1_001)
                    .unwrap(),
                AutomaticPermitDecision::Carrier(_)
            ));
        } else {
            assert!(matches!(
                reopened.begin_send_attempt_at(command_id, 1_001).unwrap(),
                PermitDecision::Permit(_)
            ));
        }
    }
}

#[test]
fn media_ledger_permanently_excludes_both_carrier_paths_after_unlink() {
    for state in ["pending", "accepted", "outcome_unknown"] {
        let (_directory, _vault, config, sender, gateway, command, attachment, _) =
            carrier_mms_command(false);
        gateway
            .install_downloaded_attachment(
                attachment.attachment_id,
                &sender.native_cipher_file(attachment.attachment_id).unwrap(),
            )
            .unwrap();
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
            .unwrap();
        let db = rusqlite::Connection::open(&config.database_path).unwrap();
        db.execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
        db.execute("INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state,tmp_id) VALUES(?,0,?,?,'media-tmp')",
            rusqlite::params![command.to_string(), attachment.attachment_id.to_string(), state]).unwrap();
        gateway
            .record_rcs_link_lifecycle(
                RcsCapabilityState::Unlinked,
                false,
                false,
                false,
                1_001,
                1_001,
            )
            .unwrap();
        gateway
            .record_rcs_explicit_unlink_completed(1_001, 1_001)
            .unwrap();
        assert_eq!(
            gateway.begin_send_attempt_at(command, 1_001).unwrap(),
            PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable),
            "{state}"
        );
        assert_eq!(
            gateway
                .begin_automatic_send_attempt(command, None, 1_001)
                .unwrap(),
            AutomaticPermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable),
            "{state}"
        );
        assert!(
            gateway
                .pending_commands()
                .unwrap()
                .iter()
                .all(|item| item.command_id != command)
        );
        assert!(
            gateway
                .pending_automatic_commands()
                .unwrap()
                .iter()
                .all(|item| item.command_id != command)
        );
        assert_eq!(attempt_count(&config, command), 0);
    }
}

#[test]
fn media_store_reopen_recovers_every_interrupted_phase_once() {
    for (state, expected) in [
        ("uploading", "pending"),
        ("reference_ready", "pending"),
        ("permit_issued", "outcome_unknown"),
        ("committed", "outcome_unknown"),
    ] {
        let (_directory, vault, config, _sender, gateway, command, attachment, _) =
            carrier_mms_command(false);
        let db = rusqlite::Connection::open(&config.database_path).unwrap();
        db.execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
        db.execute("INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state,tmp_id) VALUES(?,0,?,?,'interrupted-media')", rusqlite::params![command.to_string(), attachment.attachment_id.to_string(), state]).unwrap();
        drop(gateway);
        let reopened = unlocked(&config, &vault);
        let stored: String = db
            .query_row(
                "SELECT state FROM rcs_media_send_ledger WHERE command_id=?",
                [command.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, expected, "{state}");
        let id: String = db
            .query_row(
                "SELECT message_id FROM commands WHERE command_id=?",
                [command.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        let projected = reopened
            .rcs_media_outgoing_status(id.parse().unwrap(), 0)
            .unwrap()
            .unwrap();
        assert_eq!(
            projected.state,
            if expected == "pending" {
                RcsMediaSyncState::Sending
            } else {
                RcsMediaSyncState::OutcomeUnknown
            }
        );
        let count = reopened.pending_outbox_count().unwrap();
        let shared = unlocked(&config, &vault);
        assert_eq!(
            shared.pending_outbox_count().unwrap(),
            count,
            "second handle must not recover a live store"
        );
    }
}

#[test]
fn old_epoch_media_does_not_poison_discovery_or_erase_per_index_outcome() {
    for (initial, expected) in [
        ("accepted", "accepted"),
        ("outcome_unknown", "outcome_unknown"),
        ("committed", "outcome_unknown"),
        ("reference_ready", "refused"),
    ] {
        let (_directory, vault, config, _sender, gateway, command, attachment, conversation) =
            carrier_mms_command(false);
        let db = rusqlite::Connection::open(&config.database_path).unwrap();
        db.execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
        db.execute("INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state,tmp_id) VALUES(?,0,?,?,'epoch-media')", rusqlite::params![command.to_string(), attachment.attachment_id.to_string(), initial]).unwrap();
        let next = Vault::epoch(vault.id, 2);
        gateway
            .unlock(&next.profile, &next.header, PASSPHRASE)
            .unwrap();
        gateway.activate_epoch(2).unwrap();
        assert!(gateway.pending_rcs_media_commands(1_000).is_ok());
        let message = gateway
            .messages(conversation)
            .unwrap()
            .into_iter()
            .find(|message| message.payload.direction == Direction::Outgoing)
            .unwrap();
        assert_ne!(message.send_state, Some(SendState::FailedBeforeSubmission));
        let state: String = db
            .query_row(
                "SELECT state FROM rcs_media_send_ledger WHERE command_id=?",
                [command.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, expected);
    }
}

#[test]
fn lifecycle_only_unlink_without_completion_stays_blocked_after_reopen() {
    let (_directory, vault, config, gateway, command_id) = carrier_command();
    gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
        .unwrap();
    gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1_001,
            1_001,
        )
        .unwrap();
    drop(gateway);

    let reopened = unlocked(&config, &vault);
    assert_eq!(
        reopened.begin_send_attempt_at(command_id, 1_001).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
}

#[test]
fn lifecycle_only_completion_is_revoked_by_successor_lifecycles() {
    for successor in [RcsCapabilityState::SignedOut, RcsCapabilityState::Unlinked] {
        let (_directory, vault, config, gateway, command_id) = carrier_command();
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
            .unwrap();
        gateway
            .record_rcs_link_lifecycle(
                RcsCapabilityState::Unlinked,
                false,
                false,
                false,
                1_001,
                1_001,
            )
            .unwrap();
        gateway
            .record_rcs_explicit_unlink_completed(1_001, 1_001)
            .unwrap();
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_002, 1_002)
            .unwrap();
        gateway
            .record_rcs_link_lifecycle(successor, false, false, false, 1_003, 1_003)
            .unwrap();
        drop(gateway);

        let reopened = unlocked(&config, &vault);
        assert_eq!(
            reopened.begin_send_attempt_at(command_id, 1_003).unwrap(),
            PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
        );
    }
}

#[test]
fn first_use_lifecycle_only_completion_is_a_permitted_no_context_noop() {
    let (_directory, vault, config, gateway, command_id) = carrier_command();
    gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1_000,
            1_000,
        )
        .unwrap();
    gateway
        .record_rcs_explicit_unlink_completed(1_000, 1_000)
        .unwrap();
    drop(gateway);

    let reopened = unlocked(&config, &vault);
    assert!(matches!(
        reopened.begin_send_attempt_at(command_id, 1_000).unwrap(),
        PermitDecision::Permit(_)
    ));
}

#[test]
fn explicit_unlink_completion_rejects_missing_terminal_and_stale_lifecycles() {
    let (_directory, _vault, _config, gateway, _command_id) = carrier_command();
    assert!(
        gateway
            .record_rcs_explicit_unlink_completed(1_000, 1_000)
            .is_err()
    );

    for state in [
        RcsCapabilityState::Linked,
        RcsCapabilityState::SignedOut,
        RcsCapabilityState::NeedsRelink,
    ] {
        gateway
            .record_rcs_link_lifecycle(state, false, false, false, 1_000, 1_000)
            .unwrap();
        assert!(
            gateway
                .record_rcs_explicit_unlink_completed(1_000, 1_000)
                .is_err()
        );
    }

    gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1_001,
            1_001,
        )
        .unwrap();
    assert!(
        gateway
            .record_rcs_explicit_unlink_completed(1_002, 1_001)
            .is_err()
    );
    assert!(
        gateway
            .record_rcs_explicit_unlink_completed(0, 1_001)
            .is_err()
    );
    let (_directory, _vault, _config, fresh_gateway, _command_id) = carrier_command();
    fresh_gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
        .unwrap();
    fresh_gateway
        .verify_rcs_mapping(&observation("peer-local", 1), 1_000)
        .unwrap();
    fresh_gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1_001,
            1_001,
        )
        .unwrap();
    fresh_gateway
        .record_rcs_explicit_unlink_completed(1_001, 1_001)
        .unwrap();

    let (_directory, _vault, _config, stale_gateway, stale_command_id) = carrier_command();
    stale_gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
        .unwrap();
    stale_gateway
        .verify_rcs_mapping(&observation("peer-local", 1), 1_000)
        .unwrap();
    stale_gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1_001,
            1_001,
        )
        .unwrap();
    assert!(
        stale_gateway
            .record_rcs_explicit_unlink_completed(31_002, 31_002)
            .is_err()
    );
    assert_eq!(
        stale_gateway
            .begin_send_attempt_at(stale_command_id, 31_002)
            .unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
}

#[test]
fn explicit_unlink_authority_expires_on_every_successor_lifecycle_generation() {
    for successor in [
        RcsCapabilityState::Linked,
        RcsCapabilityState::SignedOut,
        RcsCapabilityState::NeedsRelink,
        RcsCapabilityState::Unlinked,
    ] {
        let (_directory, vault, config, gateway, command_id) = carrier_command();
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
            .unwrap();
        gateway
            .verify_rcs_mapping(&observation("peer-local", 1), 1_000)
            .unwrap();
        gateway
            .record_rcs_link_lifecycle(
                RcsCapabilityState::Unlinked,
                false,
                false,
                false,
                1_001,
                1_001,
            )
            .unwrap();
        gateway
            .record_rcs_explicit_unlink_completed(1_001, 1_001)
            .unwrap();
        if successor == RcsCapabilityState::Unlinked {
            gateway
                .record_rcs_link_lifecycle(
                    RcsCapabilityState::Linked,
                    true,
                    true,
                    true,
                    1_002,
                    1_002,
                )
                .unwrap();
            gateway
                .record_rcs_link_lifecycle(successor, false, false, false, 1_003, 1_003)
                .unwrap();
        } else {
            gateway
                .record_rcs_link_lifecycle(successor, false, false, false, 1_002, 1_002)
                .unwrap();
        }
        drop(gateway);

        let reopened = unlocked(&config, &vault);
        assert_eq!(
            reopened
                .begin_automatic_send_attempt(command_id, None, 1_003)
                .unwrap(),
            AutomaticPermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
        );
        assert_eq!(
            reopened.begin_send_attempt_at(command_id, 1_003).unwrap(),
            PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
        );
    }
}

#[test]
fn an_unlinked_observation_without_explicit_owner_action_does_not_enable_carrier() {
    let (_directory, _vault, _config, gateway, command_id) = carrier_command();
    let mut linked = observation("peer-local", 1);
    linked.google_candidate_count = 0;
    gateway.verify_rcs_mapping(&linked, 1_000).unwrap();
    let mut incidental_unlinked = linked;
    incidental_unlinked.context_revision = 2;
    incidental_unlinked.mapping_revision = 2;
    incidental_unlinked.observed_at_ms = 1_001;
    incidental_unlinked.link_state = RcsLinkState::Unlinked;
    gateway
        .verify_rcs_mapping(&incidental_unlinked, 1_001)
        .unwrap();

    assert_eq!(
        gateway.begin_send_attempt_at(command_id, 1_001).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
}

#[test]
fn observed_unlink_after_a_link_blocks_carrier_after_reopen() {
    let (_directory, vault, config, gateway, command_id) = carrier_command();
    let conversation_id = gateway
        .pending_commands()
        .unwrap()
        .pop()
        .unwrap()
        .message
        .record
        .conversation_id;
    gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
        .unwrap();
    gateway
        .verify_rcs_mapping(&observation("peer-local", 1), 1_000)
        .unwrap();
    gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            1_001,
            1_001,
        )
        .unwrap();
    assert!(gateway.rcs_mapping(conversation_id).unwrap().is_none());
    drop(gateway);

    let reopened = unlocked(&config, &vault);
    assert_eq!(
        reopened.begin_send_attempt_at(command_id, 1_001).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
}

#[test]
fn previously_linked_terminal_lifecycle_states_block_carrier_after_reopen() {
    for state in [
        RcsCapabilityState::SignedOut,
        RcsCapabilityState::NeedsRelink,
    ] {
        let (_directory, vault, config, gateway, command_id) = carrier_command();
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
            .unwrap();
        gateway
            .record_rcs_link_lifecycle(state, false, false, false, 1_001, 1_001)
            .unwrap();
        drop(gateway);

        let reopened = unlocked(&config, &vault);
        assert_eq!(
            reopened.begin_send_attempt_at(command_id, 1_001).unwrap(),
            PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
        );
    }
}

#[test]
fn terminal_link_states_do_not_fall_back_to_carrier() {
    for link_state in [RcsLinkState::NeedsRelink, RcsLinkState::SignedOut] {
        let (_directory, _vault, _config, gateway, command_id) = carrier_command();
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 999, 999)
            .unwrap();
        let mut unavailable = observation("peer-local", 1);
        unavailable.google_candidate_count = 0;
        unavailable.link_state = link_state;
        gateway.verify_rcs_mapping(&unavailable, 1_000).unwrap();
        assert_eq!(
            gateway.begin_send_attempt_at(command_id, 1_000).unwrap(),
            PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
        );
    }
}

#[test]
fn terminal_context_cannot_be_relabelled_as_an_explicit_unlink() {
    for link_state in [RcsLinkState::NeedsRelink, RcsLinkState::SignedOut] {
        let (_directory, _vault, _config, gateway, command_id) = carrier_command();
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 999, 999)
            .unwrap();
        let mut terminal = observation("peer-local", 1);
        terminal.google_candidate_count = 0;
        terminal.link_state = link_state;
        gateway.verify_rcs_mapping(&terminal, 1_000).unwrap();
        let mut unlinked = terminal;
        unlinked.link_state = RcsLinkState::Unlinked;
        assert!(gateway.update_rcs_context(&unlinked, 1_000).is_err());
        assert_eq!(
            gateway.begin_send_attempt_at(command_id, 1_000).unwrap(),
            PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
        );
    }
}

#[test]
fn carrier_only_proof_rejects_multiple_or_mixed_raw_recipients() {
    let (_directory, _vault, _config, gateway, _command_id) = carrier_command();
    let mut unknown = observation("peer-local", 1);
    unknown.google_candidate_count = 0;
    gateway.verify_rcs_mapping(&unknown, 1_000).unwrap();
    let command = gateway.pending_commands().unwrap().pop().unwrap();
    let mut proof = carrier_proof(&command);
    proof.recipients = vec!["peer-local".into(), "different-peer-local".into()];
    assert!(gateway.record_carrier_only_proof(&proof, 1_000).is_err());
}

#[test]
fn automatic_locally_available_unregistered_media_invalidates_contradicted_proof_durably() {
    let (_directory, vault, config, sender, gateway, command_id, attachment, conversation_id) =
        carrier_mms_command(true);
    gateway
        .install_downloaded_attachment(
            attachment.attachment_id,
            &sender.native_cipher_file(attachment.attachment_id).unwrap(),
        )
        .unwrap();
    record_media_carrier_proof(&gateway, &config, conversation_id);
    let retention_use = gateway
        .pending_attachment_retention_operations()
        .unwrap()
        .into_iter()
        .find(|operation| operation.kind == AttachmentUseKind::PendingSend)
        .unwrap();
    let contradictory = observation("different-peer-local", 1);

    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, Some(&contradictory), 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::MediaUnavailable)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
    gateway
        .apply_attachment_retention_response(&attachment_response(
            &retention_use,
            AttachmentUseState::Registered,
        ))
        .unwrap();
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    reopened
        .configure_attachment_retention_protocol(true)
        .unwrap();
    for operation in reopened
        .prepare_attachment_retention_operations(100)
        .unwrap()
    {
        reopened
            .apply_attachment_retention_response(&attachment_response(
                &operation,
                AttachmentUseState::Registered,
            ))
            .unwrap();
    }
    reopened.mark_attachment_retention_reconciled().unwrap();
    assert_eq!(
        reopened
            .begin_automatic_send_attempt(command_id, None, 1_001)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
}

#[test]
fn automatic_download_pending_media_invalidates_contradicted_proof_durably() {
    let (_directory, vault, config, sender, gateway, command_id, attachment, conversation_id) =
        carrier_mms_command(false);
    record_media_carrier_proof(&gateway, &config, conversation_id);
    let contradictory = observation("different-peer-local", 1);

    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, Some(&contradictory), 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::MediaUnavailable)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
    gateway
        .install_downloaded_attachment(
            attachment.attachment_id,
            &sender.native_cipher_file(attachment.attachment_id).unwrap(),
        )
        .unwrap();
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    assert_eq!(
        reopened
            .begin_automatic_send_attempt(command_id, None, 1_001)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
}

#[test]
fn automatic_fresh_carrier_proof_permits_original_sim_once_and_rcs_link_never_carrier() {
    let (_directory, _vault, config, gateway, command_id) = carrier_command();
    capture_us_region(&gateway, &config);
    let mut unknown = observation("peer-local", 1);
    unknown.google_candidate_count = 0;
    gateway.verify_rcs_mapping(&unknown, 1_000).unwrap();
    let command = gateway.pending_commands().unwrap().pop().unwrap();
    gateway
        .record_carrier_only_proof(&carrier_proof(&command), 1_000)
        .unwrap();

    let AutomaticPermitDecision::Carrier(permitted) = gateway
        .begin_automatic_send_attempt(command_id, None, 1_000)
        .unwrap()
    else {
        panic!("fresh proof must permit carrier");
    };
    assert_eq!(permitted.subscription_id, "android-subscription-7");
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, None, 1_001)
            .unwrap(),
        AutomaticPermitDecision::AlreadyAttempted(SendState::AttemptRecorded)
    );
    assert_eq!(attempt_count(&config, command_id), 1);

    let (_directory, _vault, config, gateway, command_id, _current) = rcs_command("peer-local");
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, None, 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::MappingUnproven)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
}

#[test]
fn automatic_restore_history_and_epoch_fences_reject_without_attempts() {
    let (_directory, _vault, config, gateway, command_id) = carrier_command();
    gateway.mark_restored_gateway().unwrap();
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, None, 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::RestoreGuarded)
    );
    assert_eq!(attempt_count(&config, command_id), 0);

    let (_directory, vault, config, gateway, command_id) = carrier_command();
    drop(gateway);
    encrypted_connection(&config)
        .execute(
            "UPDATE command_ledger SET historical=1 WHERE command_id=?",
            [command_id.to_string()],
        )
        .unwrap();
    let gateway = unlocked(&config, &vault);
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, None, 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::Historical)
    );
    assert_eq!(attempt_count(&config, command_id), 0);

    let (_directory, vault, config, gateway, command_id) = carrier_command();
    let epoch_two = Vault::epoch(vault.id, 2);
    gateway
        .unlock(&epoch_two.profile, &epoch_two.header, PASSPHRASE)
        .unwrap();
    gateway.activate_epoch(2).unwrap();
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, None, 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::StaleEpoch)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
}

#[test]
fn concurrent_cross_api_admissions_create_exactly_one_rcs_attempt_and_uuid() {
    let (_directory, _vault, config, gateway, command_id, current) = rcs_command("peer-local");
    let barrier = Arc::new(Barrier::new(2));
    let automatic_client = gateway.clone();
    let rcs_client = gateway.clone();
    let automatic_observation = current.clone();
    let rcs_observation = current;
    let automatic_barrier = barrier.clone();
    let rcs_barrier = barrier;

    let (automatic, strict) = std::thread::scope(|scope| {
        let automatic = scope.spawn(|| {
            automatic_barrier.wait();
            automatic_client.begin_automatic_send_attempt(
                command_id,
                Some(&automatic_observation),
                1_000,
            )
        });
        let strict = scope.spawn(|| {
            rcs_barrier.wait();
            rcs_client.begin_rcs_send_attempt(command_id, &rcs_observation, 1_000)
        });
        (automatic.join().unwrap(), strict.join().unwrap())
    });

    let winning_tmp_id = match (automatic, strict) {
        (
            Ok(AutomaticPermitDecision::Rcs(permit)),
            Err(Error::AlreadyAttempted(SendState::AttemptRecorded)),
        ) => permit.tmp_id().to_owned(),
        (Ok(AutomaticPermitDecision::AlreadyAttempted(SendState::AttemptRecorded)), Ok(permit)) => {
            permit.tmp_id().to_owned()
        }
        results => panic!("expected one permit and one recorded-attempt refusal, got {results:?}"),
    };
    assert_eq!(attempt_count(&config, command_id), 1);
    let connection = encrypted_connection(&config);
    let (attempts, tmp_id): (i64, String) = connection
        .query_row(
            "SELECT COUNT(*),r.tmp_id FROM attempts a JOIN rcs_send_ledger r USING(command_id) WHERE a.command_id=? AND a.finalized_transport='rcs'",
            [command_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(attempts, 1);
    assert_eq!(tmp_id, winning_tmp_id);
}

#[test]
fn automatic_carrier_upgrade_remains_frozen_as_rcs_outcome_unknown_after_reopen() {
    let (_directory, vault, config, gateway, command_id) = carrier_command();
    let current = observation("peer-local", 1);
    gateway.verify_rcs_mapping(&current, 1_000).unwrap();
    let AutomaticPermitDecision::Rcs(first) = gateway
        .begin_automatic_send_attempt(command_id, Some(&current), 1_000)
        .unwrap()
    else {
        panic!("expected RCS upgrade");
    };
    drop(gateway);

    let reopened = unlocked(&config, &vault);
    assert_eq!(
        reopened
            .begin_automatic_send_attempt(command_id, None, 1_001)
            .unwrap(),
        AutomaticPermitDecision::AlreadyAttempted(SendState::OutcomeUnknown)
    );
    let connection = encrypted_connection(&config);
    let (transport, tmp_id): (String, String) = connection
        .query_row(
            "SELECT a.finalized_transport,r.tmp_id FROM attempts a JOIN rcs_send_ledger r USING(command_id) WHERE a.command_id=?",
            [command_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(transport, "rcs");
    assert_eq!(tmp_id, first.tmp_id());
}

#[test]
fn automatic_original_sim_mismatch_invalidates_existing_proof_across_reopen() {
    let (_directory, vault, config, gateway, command_id) =
        carrier_command_on_sim("android-subscription-8");
    capture_us_region(&gateway, &config);
    let mut unknown = observation("peer-local", 1);
    unknown.google_candidate_count = 0;
    gateway.verify_rcs_mapping(&unknown, 1_000).unwrap();
    let command = gateway.pending_commands().unwrap().pop().unwrap();
    gateway
        .record_carrier_only_proof(&carrier_proof(&command), 1_000)
        .unwrap();
    let wrong_sim = observation("peer-local", 2);
    assert!(matches!(
        gateway.verify_rcs_mapping(&wrong_sim, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));

    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, Some(&wrong_sim), 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::MappingUnproven)
    );
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, None, 1_001)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
    drop(gateway);
    assert_eq!(
        unlocked(&config, &vault)
            .begin_automatic_send_attempt(command_id, None, 1_001)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
    assert_eq!(rcs_ledger_count(&config, command_id), 0);
}

#[test]
fn upgraded_carrier_rcs_retry_and_explicit_unknown_resend_preserve_finalization_rules() {
    let (_directory, vault, config, gateway, command_id) = carrier_command();
    let current = observation("peer-local", 1);
    gateway.verify_rcs_mapping(&current, 1_000).unwrap();
    let AutomaticPermitDecision::Rcs(first) = gateway
        .begin_automatic_send_attempt(command_id, Some(&current), 1_000)
        .unwrap()
    else {
        panic!("expected RCS upgrade");
    };
    gateway
        .record_send_result(command_id, SendResult::FailedBeforeSubmission)
        .unwrap();
    let retry = gateway
        .retry_rcs_failed_before_submission(command_id, &current, 1_001)
        .unwrap();
    assert_eq!(retry.tmp_id(), first.tmp_id());

    drop(gateway);
    let gateway = unlocked(&config, &vault);
    let resend = gateway.resend_rcs_outcome_unknown(command_id).unwrap();
    let connection = encrypted_connection(&config);
    let resend_tmp_id: String = connection
        .query_row(
            "SELECT tmp_id FROM rcs_send_ledger WHERE command_id=?",
            [resend.command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_ne!(resend_tmp_id, first.tmp_id());
    assert_eq!(attempt_count(&config, resend.command_id), 0);
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(resend.command_id, Some(&current), 1_002)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::NotReceived)
    );
    assert_eq!(attempt_count(&config, resend.command_id), 0);
}

#[test]
fn stale_foreign_and_database_error_refusals_do_not_revoke_current_mapping() {
    for refusal in 0..2 {
        let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
        let conversation_id = command_conversation(&gateway);
        let mut refused = current;
        let now_ms = if refusal == 0 {
            1_000 + RCS_MAPPING_FRESHNESS_MS + 1
        } else {
            refused.google_conversation_id = "foreign-google-conversation".into();
            1_000
        };
        assert!(
            gateway
                .begin_rcs_send_attempt(command_id, &refused, now_ms)
                .is_err()
        );
        assert_eq!(attempt_count(&config, command_id), 0);
        drop(gateway);
        let reopened = unlocked(&config, &vault);
        assert!(reopened.rcs_mapping(conversation_id).unwrap().is_some());
    }

    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    let conversation_id = command_conversation(&gateway);
    drop(gateway);
    let connection = encrypted_connection(&config);
    connection
        .execute(
            "UPDATE metadata SET v='not-json' WHERE k='rcs_mapping_context_v1'",
            [],
        )
        .unwrap();
    drop(connection);
    let reopened = unlocked(&config, &vault);
    assert_eq!(
        reopened
            .begin_rcs_send_attempt(command_id, &current, 1_000)
            .unwrap_err(),
        Error::Database
    );
    assert!(reopened.rcs_mapping(conversation_id).unwrap().is_some());
    assert_eq!(attempt_count(&config, command_id), 0);
}

#[test]
fn stale_future_and_foreign_routing_refusals_preserve_current_authority() {
    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    let mut stale = current.clone();
    stale.observed_at_ms = 1_000 - RCS_MAPPING_FRESHNESS_MS - 1;
    stale.outgoing.sim_payload.two += 1;
    assert!(
        gateway
            .begin_rcs_send_attempt(command_id, &stale, 1_000)
            .is_err()
    );
    assert_eq!(attempt_count(&config, command_id), 0);
    assert_eq!(rcs_ledger_count(&config, command_id), 0);
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    let permit = reopened
        .begin_rcs_send_attempt(command_id, &current, 1_000)
        .unwrap();
    assert!(uuid::Uuid::parse_str(permit.tmp_id()).is_ok());

    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    let mut future = current.clone();
    future.observed_at_ms = 1_001;
    future.outgoing.sim_payload.two += 1;
    assert_eq!(
        gateway
            .begin_automatic_send_attempt(command_id, Some(&future), 1_000)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::MappingUnproven)
    );
    assert_eq!(attempt_count(&config, command_id), 0);
    assert_eq!(rcs_ledger_count(&config, command_id), 0);
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    assert!(matches!(
        reopened
            .begin_automatic_send_attempt(command_id, Some(&current), 1_000)
            .unwrap(),
        AutomaticPermitDecision::Rcs(_)
    ));

    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    let first = gateway
        .begin_rcs_send_attempt(command_id, &current, 1_000)
        .unwrap();
    let tmp_id = first.tmp_id().to_owned();
    gateway
        .record_send_result(command_id, SendResult::FailedBeforeSubmission)
        .unwrap();
    let mut foreign = current.clone();
    foreign.google_conversation_id = "foreign-google-conversation".into();
    foreign.outgoing.sim_payload.two += 1;
    assert!(
        gateway
            .retry_rcs_failed_before_submission(command_id, &foreign, 1_000)
            .is_err()
    );
    assert_eq!(attempt_count(&config, command_id), 1);
    drop(gateway);
    let reopened = unlocked(&config, &vault);
    let retry = reopened
        .retry_rcs_failed_before_submission(command_id, &current, 1_000)
        .unwrap();
    assert_eq!(retry.tmp_id(), tmp_id);
    assert_eq!(attempt_count(&config, command_id), 1);
}

#[test]
fn admission_does_not_recover_or_replace_legacy_context() {
    let (_directory, vault, config, gateway, command_id, current) = rcs_command("peer-local");
    let conversation_id = command_conversation(&gateway);
    drop(gateway);
    let connection = encrypted_connection(&config);
    connection
        .execute(
            "UPDATE metadata SET v=? WHERE k='rcs_mapping_context_v1'",
            [r#"{"link_generation":1,"session_generation":1,"context_revision":1}"#],
        )
        .unwrap();
    drop(connection);

    let reopened = unlocked(&config, &vault);
    assert!(
        reopened
            .begin_rcs_send_attempt(command_id, &current, 1_000)
            .is_err()
    );
    assert!(reopened.rcs_mapping(conversation_id).unwrap().is_some());
    assert_eq!(attempt_count(&config, command_id), 0);
    assert_eq!(rcs_ledger_count(&config, command_id), 0);

    let fresh = fresh_reobservation(current);
    assert!(matches!(
        reopened.verify_rcs_mapping(&fresh, 1_001).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
}

fn explicit_resend_echo() -> (
    tempfile::TempDir,
    Vault,
    ClientConfig,
    Client,
    CommandId,
    RcsMappingObservation,
    Envelope,
) {
    let (directory, vault, config, gateway, command_id, observation) = rcs_command("peer-local");
    gateway
        .begin_rcs_send_attempt(command_id, &observation, 1_000)
        .unwrap();
    drop(gateway);
    let gateway = unlocked(&config, &vault);
    let queued = gateway.resend_rcs_outcome_unknown(command_id).unwrap();
    let mut server = Server::default();
    server.upload(&gateway);
    let echo = server
        .log
        .into_iter()
        .find(|envelope| envelope.command_id == Some(queued.command_id))
        .unwrap();
    (
        directory,
        vault,
        config,
        gateway,
        queued.command_id,
        observation,
        echo,
    )
}

#[test]
fn explicit_resend_echo_at_a_different_cursor_remains_duplicate() {
    let (_directory, _vault, _config, gateway, command_id, observation, echo) =
        explicit_resend_echo();
    let cursor = Cursor(gateway.receive_cursor().unwrap().0 + 1);
    assert_eq!(
        gateway.ingest(&echo, cursor).unwrap(),
        IngestResult::Journaled
    );
    gateway.apply_pending(100).unwrap();
    gateway
        .begin_rcs_send_attempt(command_id, &observation, 1_000)
        .unwrap();

    assert_eq!(
        gateway.ingest(&echo, Cursor(cursor.0 + 1)).unwrap(),
        IngestResult::Duplicate
    );
    assert_eq!(gateway.apply_pending(100).unwrap().applied, 0);
    assert_eq!(
        gateway
            .begin_rcs_send_attempt(command_id, &observation, 1_000)
            .unwrap_err(),
        Error::AlreadyAttempted(SendState::AttemptRecorded)
    );
}

#[test]
fn explicit_resend_echo_from_snapshot_never_receives_a_permit() {
    let (_directory, _vault, _config, gateway, command_id, observation, echo) =
        explicit_resend_echo();
    let cursor = Cursor(gateway.receive_cursor().unwrap().0 + 1);
    let snapshot = gateway
        .begin_snapshot(cursor, 1, SnapshotPurpose::Resync)
        .unwrap();
    gateway
        .append_snapshot_page(
            snapshot.generation,
            &[SnapshotRecord {
                cursor,
                envelope: echo,
            }],
        )
        .unwrap();
    gateway.finish_snapshot(snapshot.generation).unwrap();
    gateway.apply_pending(100).unwrap();

    assert!(
        gateway
            .begin_rcs_send_attempt(command_id, &observation, 1_000)
            .is_err()
    );
}

#[test]
fn explicit_resend_echo_retired_by_epoch_cutover_never_receives_a_permit() {
    let (_directory, vault, _config, gateway, command_id, observation, echo) =
        explicit_resend_echo();
    let cursor = Cursor(gateway.receive_cursor().unwrap().0 + 1);
    assert_eq!(
        gateway.ingest(&echo, cursor).unwrap(),
        IngestResult::Journaled
    );
    gateway.apply_pending(100).unwrap();
    let epoch_two = Vault::epoch(vault.id, 2);
    gateway
        .unlock(&epoch_two.profile, &epoch_two.header, PASSPHRASE)
        .unwrap();
    gateway.activate_epoch(2).unwrap();

    assert!(
        gateway
            .begin_rcs_send_attempt(command_id, &observation, 1_000)
            .is_err()
    );
}

#[test]
fn explicit_resend_echo_under_restore_guard_never_receives_a_permit() {
    let (_directory, _vault, _config, gateway, command_id, observation, echo) =
        explicit_resend_echo();
    let cursor = Cursor(gateway.receive_cursor().unwrap().0 + 1);
    assert_eq!(
        gateway.ingest(&echo, cursor).unwrap(),
        IngestResult::Journaled
    );
    gateway.apply_pending(100).unwrap();
    gateway.mark_restored_gateway().unwrap();

    assert!(
        gateway
            .begin_rcs_send_attempt(command_id, &observation, 1_000)
            .is_err()
    );
}

#[test]
fn non_resend_self_addressed_rcs_echo_stays_duplicate() {
    let (_directory, _vault, config, gateway, _command_id, _observation) =
        rcs_command("peer-local");
    let queued = gateway
        .queue_send(
            OutgoingSms {
                conversation_id: command_conversation(&gateway),
                recipients: vec!["peer-local".into()],
                body: String::from('\0'),
            },
            GatewayRoute::RcsLink {
                gateway_device_id: config.device_id,
            },
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&gateway);
    let echo = server
        .log
        .into_iter()
        .find(|envelope| envelope.command_id == Some(queued.command_id))
        .unwrap();
    let cursor = Cursor(gateway.receive_cursor().unwrap().0 + 1);

    assert_eq!(
        gateway.ingest(&echo, cursor).unwrap(),
        IngestResult::Duplicate
    );
    assert_eq!(gateway.apply_pending(100).unwrap().applied, 0);
}

#[test]
fn resend_addressed_to_another_gateway_stays_duplicate_and_has_no_authority() {
    let (_directory, _vault, config, gateway, _command_id, _observation) =
        rcs_command("peer-local");
    let queued = gateway
        .queue_send(
            OutgoingSms {
                conversation_id: command_conversation(&gateway),
                recipients: vec!["peer-local".into()],
                body: String::from('\0'),
            },
            GatewayRoute::RcsLink {
                gateway_device_id: DeviceId::new(),
            },
        )
        .unwrap();
    let connection = encrypted_connection(&config);
    connection
        .execute(
            "INSERT INTO rcs_send_ledger(command_id,tmp_id,mapping_revision,proof_digest,google_conversation_id,attempted_at_ms,retry_of_command_id) VALUES(?,?,?,?,?,?,?)",
            rusqlite::params![
                queued.command_id.to_string(),
                uuid::Uuid::new_v4().to_string(),
                1_u64,
                vec![0_u8; 32],
                "conversation-local",
                0_i64,
                CommandId::new().to_string(),
            ],
        )
        .unwrap();
    drop(connection);
    let mut server = Server::default();
    server.upload(&gateway);
    let echo = server
        .log
        .into_iter()
        .find(|envelope| envelope.command_id == Some(queued.command_id))
        .unwrap();
    let cursor = Cursor(gateway.receive_cursor().unwrap().0 + 1);

    assert_eq!(
        gateway.ingest(&echo, cursor).unwrap(),
        IngestResult::Duplicate
    );
    assert_eq!(gateway.apply_pending(100).unwrap().applied, 0);
    assert_eq!(
        gateway
            .begin_rcs_send_attempt(queued.command_id, &observation("peer-local", 1), 1_000)
            .unwrap_err(),
        Error::NotFound
    );
}

/// A 1:1 RCS reply whose target already has a Google identity in the mapped Google conversation.
#[test]
fn native_reply_commit_projection_names_the_target_google_message() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let sender_config = config(&directory, "sender-native-reply", &vault);
    let gateway_config = config(&directory, "gateway-native-reply", &vault);
    let sender = unlocked(&sender_config, &vault);
    let gateway = unlocked(&gateway_config, &vault);
    let target = sender
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "peer-local".into(),
            body: "meet at the big oak".into(),
            provider_message_id: Some("provider-native-target".into()),
            imported: true,
        })
        .unwrap();
    let current = observation("peer-local", 1);
    let draft = sender
        .create_compose_draft(Some(target.conversation_id))
        .unwrap();
    let draft = sender
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "sounds good".into(),
                recipients: vec!["peer-local".into()],
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: gateway_config.device_id,
                    subscription_id: "android-subscription-7".into(),
                }),
                attachment_ids: vec![],
            },
        )
        .unwrap();
    let queued = sender
        .send_compose_draft_with_options(
            draft.draft_id,
            draft.revision,
            ComposeSendOptions {
                reply_to: Some(target.message_id),
                ..ComposeSendOptions::default()
            },
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&sender);
    server.sync(&gateway);
    assert!(matches!(
        gateway.verify_rcs_mapping(&current, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    // The target's Google identity, recorded as receive would record it.
    encrypted_connection(&gateway_config)
        .execute(
            "INSERT INTO rcs_message_identities(google_message_id,google_conversation_id,conversation_id,ownership_generation,message_id) VALUES(?,?,?,?,?)",
            rusqlite::params![
                "google-target",
                "conversation-local",
                target.conversation_id.to_string(),
                1,
                target.message_id.to_string()
            ],
        )
        .unwrap();

    let preparation = gateway
        .prepare_native_rcs_send(queued.command_id, 1_000)
        .unwrap();
    let projection = gateway
        .begin_native_rcs_send(preparation, &current, 1_000)
        .unwrap();
    assert_eq!(
        projection.reply_to_google_message_id.as_deref(),
        Some("google-target")
    );
    assert_eq!(
        serde_json::to_value(&projection).unwrap()["reply_to_google_message_id"],
        "google-target"
    );
}

/// A reply with two images becomes two native media commits. Only the first names the target, so
/// the second image does not become another quoted message.
#[test]
fn native_media_reply_names_the_target_only_on_its_first_image() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let sender_config = config(&directory, "sender-native-media-reply", &vault);
    let gateway_config = config(&directory, "gateway-native-media-reply", &vault);
    let sender = unlocked(&sender_config, &vault);
    let gateway = unlocked(&gateway_config, &vault);
    let target = sender
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "peer-local".into(),
            body: "look at these".into(),
            provider_message_id: Some("provider-native-media-target".into()),
            imported: true,
        })
        .unwrap();
    let current = observation("peer-local", 1);
    let mut attachment_ids = Vec::new();
    for name in ["first.png", "second.png"] {
        let picture = directory.path().join(name);
        let bytes = [b"\x89PNG\r\n\x1a\n".as_slice(), &[name.len() as u8; 256]].concat();
        fs::write(&picture, bytes).unwrap();
        attachment_ids.push(
            sender
                .prepare_attachment(&picture, "image/png", name)
                .unwrap()
                .attachment_id,
        );
    }
    let draft = sender
        .create_compose_draft(Some(target.conversation_id))
        .unwrap();
    let draft = sender
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "two of them".into(),
                recipients: vec!["peer-local".into()],
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: gateway_config.device_id,
                    subscription_id: "android-subscription-7".into(),
                }),
                attachment_ids,
            },
        )
        .unwrap();
    let queued = sender
        .send_compose_draft_with_options(
            draft.draft_id,
            draft.revision,
            ComposeSendOptions {
                reply_to: Some(target.message_id),
                ..ComposeSendOptions::default()
            },
        )
        .unwrap();
    let mut objects = crate::c4_media::Objects::default();
    assert_eq!(objects.upload_all(&sender), 2);
    let mut server = Server::default();
    server.upload(&sender);
    server.sync(&gateway);
    for (position, download) in gateway.pending_downloads().unwrap().iter().enumerate() {
        let path = directory.path().join(format!("download-{position}.bin"));
        objects.download_to(download, &path);
        gateway
            .install_downloaded_attachment(download.attachment_id, &path)
            .unwrap();
    }
    assert!(matches!(
        gateway.verify_rcs_mapping(&current, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    encrypted_connection(&gateway_config)
        .execute(
            "INSERT INTO rcs_message_identities(google_message_id,google_conversation_id,conversation_id,ownership_generation,message_id) VALUES(?,?,?,?,?)",
            rusqlite::params![
                "google-target",
                "conversation-local",
                target.conversation_id.to_string(),
                1,
                target.message_id.to_string()
            ],
        )
        .unwrap();

    let send_observation = observation("peer-local", 2);
    let outcome = gateway
        .verify_rcs_send_mapping(&send_observation, queued.command_id, 1_000)
        .unwrap();
    assert!(
        matches!(outcome, RcsMappingOutcome::Mapped(_)),
        "{outcome:?}"
    );
    // The carrier permit leaves a mapped picture to the RCS media work, which materializes its rows.
    assert!(matches!(
        gateway.begin_send_attempt(queued.command_id).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    ));
    for index in 0..2_u32 {
        gateway
            .mark_rcs_media_uploading(queued.command_id, index)
            .unwrap();
        // A 32-byte zero key and a 264-byte image: the shape the Go upload hands back.
        let reference = serde_json::json!({
            "media_id": format!("media-{index}"),
            "key": format!("{}=", "A".repeat(43)),
            "mime": "image/png",
            "size": 264,
            "name": if index == 0 { "first.png" } else { "second.png" },
        })
        .to_string();
        gateway
            .mark_rcs_media_reference_ready(queued.command_id, index, &reference, 1_000)
            .unwrap();
        let preparation = gateway
            .prepare_native_rcs_media_send(queued.command_id, index, 1_000)
            .unwrap();
        let projection = gateway
            .begin_native_rcs_send(preparation, &send_observation, 1_000)
            .unwrap();
        assert_eq!(
            projection.reply_to_google_message_id.as_deref(),
            (index == 0).then_some("google-target"),
            "attachment {index}"
        );
        // The host reports the attachment accepted, which lets the next index start.
        gateway
            .record_rcs_media_commit(queued.command_id, index)
            .unwrap();
        gateway
            .record_rcs_media_outcome(queued.command_id, index, "ok")
            .unwrap();
        gateway
            .record_rcs_media_outcome(queued.command_id, index, "ok")
            .unwrap();
    }
    let state = |client: &Client, index| {
        let id: String = encrypted_connection(&gateway_config)
            .query_row(
                "SELECT message_id FROM commands WHERE command_id=?",
                [queued.command_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        client
            .rcs_media_outgoing_status(id.parse().unwrap(), index)
            .unwrap()
            .unwrap()
            .state
    };
    assert_eq!(state(&gateway, 0), RcsMediaSyncState::Sending);
    assert_eq!(state(&gateway, 1), RcsMediaSyncState::Sending);
    assert_eq!(gateway.expire_rcs_media_confirmations_at(999).unwrap(), 0);
    encrypted_connection(&gateway_config)
        .execute(
            "INSERT INTO metadata(k,v) VALUES('rcs-media-confirm:bogus:0','1')",
            [],
        )
        .unwrap();
    assert_eq!(
        gateway.expire_rcs_media_confirmations_at(120_999).unwrap(),
        0
    );
    drop(gateway);
    let gateway = unlocked(&gateway_config, &vault);
    let unsealed_before: i64 = encrypted_connection(&gateway_config)
        .query_row(
            "SELECT COUNT(*) FROM outbox WHERE state='unsealed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        gateway.expire_rcs_media_confirmations_at(121_000).unwrap(),
        2
    );
    let unsealed_after: i64 = encrypted_connection(&gateway_config)
        .query_row(
            "SELECT COUNT(*) FROM outbox WHERE state='unsealed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(unsealed_after >= unsealed_before + 2);
    assert_eq!(state(&gateway, 0), RcsMediaSyncState::OutcomeUnknown);
    assert_eq!(state(&gateway, 1), RcsMediaSyncState::OutcomeUnknown);
    gateway
        .record_rcs_media_outcome(queued.command_id, 0, "ok")
        .unwrap();
    assert_eq!(state(&gateway, 0), RcsMediaSyncState::OutcomeUnknown);
    assert_eq!(
        gateway.expire_rcs_media_confirmations_at(121_001).unwrap(),
        0
    );
    let accepted: i64 = encrypted_connection(&gateway_config)
        .query_row(
            "SELECT COUNT(*) FROM rcs_media_send_ledger WHERE command_id=? AND state='accepted'",
            [queued.command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(accepted, 2);
}

#[test]
fn media_with_caption_splits_into_media_then_caption_with_distinct_tmp_ids_echo_and_aggregate_status()
 {
    assert_media_caption_echo_settles("ok", false);
}

#[test]
fn unknown_caption_outcome_can_be_verified_sent_and_synced() {
    assert_media_caption_echo_settles("timeout", false);
}

#[test]
fn captured_caption_before_tagged_echo_settles_from_later_receipt() {
    assert_media_caption_echo_settles("timeout", true);
}

fn assert_media_caption_echo_settles(outcome: &str, capture_first: bool) {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let sender_config = config(&directory, "split-sender", &vault);
    let gateway_config = config(&directory, "split-gateway", &vault);
    let sender = unlocked(&sender_config, &vault);
    let gateway = unlocked(&gateway_config, &vault);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1, 1_000)
        .unwrap();
    let current = observation("peer-local", 1);
    gateway
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: gateway_config.device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now_ms,
                capability_revision: 2,
                feature_bits: 1,
                linked_since_ms: Some(now_ms),
            },
            &[],
            now_ms,
        )
        .unwrap();

    let target = sender
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "peer-local".into(),
            body: "reply target".into(),
            provider_message_id: Some("provider-target".into()),
            imported: true,
        })
        .unwrap();
    let mut attachment_ids = Vec::new();
    for name in ["first.png", "second.png"] {
        let picture = directory.path().join(name);
        let bytes = [b"\x89PNG\r\n\x1a\n".as_slice(), &[name.len() as u8; 256]].concat();
        fs::write(&picture, bytes).unwrap();
        attachment_ids.push(
            sender
                .prepare_attachment(&picture, "image/png", name)
                .unwrap()
                .attachment_id,
        );
    }
    let draft = sender
        .create_compose_draft(Some(target.conversation_id))
        .unwrap();
    let draft = sender
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "two of them".into(),
                recipients: vec!["peer-local".into()],
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: gateway_config.device_id,
                    subscription_id: "android-subscription-7".into(),
                }),
                attachment_ids,
            },
        )
        .unwrap();
    let queued = sender
        .send_compose_draft_with_options(
            draft.draft_id,
            draft.revision,
            ComposeSendOptions {
                reply_to: Some(target.message_id),
                ..ComposeSendOptions::default()
            },
        )
        .unwrap();
    let mut objects = crate::c4_media::Objects::default();
    assert_eq!(objects.upload_all(&sender), 2);
    let mut server = Server::default();
    server.upload(&sender);
    server.sync(&gateway);
    for (position, download) in gateway.pending_downloads().unwrap().iter().enumerate() {
        let path = directory.path().join(format!("download-{position}.bin"));
        objects.download_to(download, &path);
        gateway
            .install_downloaded_attachment(download.attachment_id, &path)
            .unwrap();
    }
    assert!(matches!(
        gateway.verify_rcs_mapping(&current, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    let ownership = gateway
        .begin_rcs_link_ownership(target.conversation_id, 0)
        .unwrap();
    encrypted_connection(&gateway_config)
        .execute(
            "INSERT INTO rcs_message_identities(google_message_id,google_conversation_id,conversation_id,ownership_generation,message_id) VALUES(?,?,?,?,?)",
            rusqlite::params![
                "google-target",
                "conversation-local",
                target.conversation_id.to_string(),
                ownership.ownership_generation as i64,
                target.message_id.to_string()
            ],
        )
        .unwrap();
    let send_observation = observation("peer-local", 2);
    assert!(matches!(
        gateway
            .verify_rcs_send_mapping(&send_observation, queued.command_id, 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));

    // Discovery materializes attachment rows + pending caption row.
    let pending = gateway.pending_rcs_media_commands(1_000).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].command_id, queued.command_id);
    assert!(
        !gateway
            .has_pending_rcs_media_caption(queued.command_id)
            .unwrap()
    );
    assert!(
        gateway
            .prepare_native_rcs_media_caption_send(queued.command_id, 1_000)
            .is_err()
    );

    let mut media_tmp_ids = Vec::new();
    for index in 0..2_u32 {
        gateway
            .mark_rcs_media_uploading(queued.command_id, index)
            .unwrap();
        let reference = serde_json::json!({
            "media_id": format!("media-{index}"),
            "key": format!("{}=", "A".repeat(43)),
            "mime": "image/png",
            "size": 264,
            "name": if index == 0 { "first.png" } else { "second.png" },
        })
        .to_string();
        gateway
            .mark_rcs_media_reference_ready(queued.command_id, index, &reference, 1_000)
            .unwrap();
        let preparation = gateway
            .prepare_native_rcs_media_send(queued.command_id, index, 1_000)
            .unwrap();
        let projection = gateway
            .begin_native_rcs_send(preparation, &send_observation, 1_000)
            .unwrap();
        assert_eq!(
            projection.message_body, "",
            "attachment {index} is media-only"
        );
        assert!(projection.media.is_some());
        assert_eq!(
            projection.reply_to_google_message_id.as_deref(),
            (index == 0).then_some("google-target"),
            "reply_to stays only on attachment 0"
        );
        media_tmp_ids.push(projection.tmp_id);
        gateway
            .record_rcs_media_commit(queued.command_id, index)
            .unwrap();
        gateway
            .record_rcs_media_outcome(queued.command_id, index, "ok")
            .unwrap();
        if index == 0 {
            assert!(
                !gateway
                    .has_pending_rcs_media_caption(queued.command_id)
                    .unwrap()
            );
        }
    }

    // All attachments accepted -> caption is now eligible and command stays in pending_rcs_media_commands.
    assert!(
        gateway
            .has_pending_rcs_media_caption(queued.command_id)
            .unwrap()
    );
    let pending_for_caption = gateway.pending_rcs_media_commands(1_050).unwrap();
    assert_eq!(pending_for_caption.len(), 1);
    assert_eq!(pending_for_caption[0].command_id, queued.command_id);

    let caption_prep = gateway
        .prepare_native_rcs_media_caption_send(queued.command_id, 1_050)
        .unwrap();
    let caption_projection = gateway
        .begin_native_rcs_send(caption_prep, &send_observation, 1_050)
        .unwrap();
    assert_eq!(caption_projection.message_body, "two of them");
    assert_eq!(caption_projection.media, None);
    assert_eq!(caption_projection.reply_to_google_message_id, None);
    assert!(!media_tmp_ids.contains(&caption_projection.tmp_id));
    let caption_tmp_id = caption_projection.tmp_id;

    gateway
        .record_rcs_media_caption_commit(queued.command_id)
        .unwrap();
    gateway
        .record_rcs_media_caption_outcome(queued.command_id, outcome, 1_060)
        .unwrap();
    {
        use rusqlite::OptionalExtension as _;
        let conn = encrypted_connection(&gateway_config);
        let state: String = conn
            .query_row(
                "SELECT state FROM rcs_media_caption_ledger WHERE command_id=?",
                [queued.command_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        let marker: Option<String> = conn
            .query_row(
                "SELECT v FROM metadata WHERE k=?",
                [format!("rcs-media-caption-confirm:{}", queued.command_id)],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        match outcome {
            "ok" => {
                assert_eq!(state, "accepted");
                assert_eq!(marker.as_deref(), Some("1050"));
            }
            "timeout" => {
                assert_eq!(state, "outcome_unknown");
                assert_eq!(marker, None);
            }
            other => panic!("unexpected caption outcome in test: {other}"),
        }
    }
    assert_eq!(gateway.rcs_message_status(queued.message_id).unwrap(), None);
    assert!(
        !gateway
            .has_pending_rcs_media_caption(queued.command_id)
            .unwrap()
    );
    assert!(
        gateway
            .pending_rcs_media_commands(1_060)
            .unwrap()
            .is_empty()
    );

    // Outgoing echoes for attachments and caption match to the same Peppy message.
    let echo_attachment = |name: &str, media_ref: &str| RcsIncomingAttachment {
        original_index: 0,
        media_type: "image/png".into(),
        display_name: name.into(),
        plaintext_bytes: 264,
        too_large: false,
        media_ref: media_ref.into(),
    };
    for (index, tmp_id) in media_tmp_ids.iter().enumerate() {
        assert_eq!(
            gateway
                .ingest_rcs_projected_record(
                    target.conversation_id,
                    ownership.ownership_generation,
                    RcsProjectedRecord {
                        google_message_id: format!("gm-att-{index}"),
                        google_conversation_id: "conversation-local".into(),
                        direction: Direction::Outgoing,
                        body: String::new(),
                        sent_at_ms: Some(1_100 + index as i64),
                        tmp_id: Some(tmp_id.clone()),
                        alternate_message_ids: vec![],
                        rcs_reported: true,
                        e2ee_reported: Some(true),
                        attachments: vec![echo_attachment(
                            if index == 0 {
                                "first.png"
                            } else {
                                "second.png"
                            },
                            &format!("ref-{index}"),
                        )],
                    },
                )
                .unwrap(),
            RcsReceiveOutcome::OutgoingMatched
        );
    }

    // Caption echo with non-empty attachments is rejected.
    assert_eq!(
        gateway
            .ingest_rcs_projected_record(
                target.conversation_id,
                ownership.ownership_generation,
                RcsProjectedRecord {
                    google_message_id: "gm-cap-bad".into(),
                    google_conversation_id: "conversation-local".into(),
                    direction: Direction::Outgoing,
                    body: "two of them".into(),
                    sent_at_ms: Some(1_110),
                    tmp_id: Some(caption_tmp_id.clone()),
                    alternate_message_ids: vec![],
                    rcs_reported: true,
                    e2ee_reported: Some(true),
                    attachments: vec![echo_attachment("bad.png", "bad-ref")],
                },
            )
            .unwrap(),
        RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict)
    );

    let mut capture_snapshot = None;
    if capture_first {
        assert_eq!(
            gateway
                .ingest_rcs_projected_record(
                    target.conversation_id,
                    ownership.ownership_generation,
                    RcsProjectedRecord {
                        google_message_id: "gm-cap-0".into(),
                        google_conversation_id: "conversation-local".into(),
                        direction: Direction::Outgoing,
                        body: "two of them".into(),
                        sent_at_ms: Some(1_120),
                        tmp_id: None,
                        alternate_message_ids: vec![],
                        rcs_reported: true,
                        e2ee_reported: Some(true),
                        attachments: vec![],
                    },
                )
                .unwrap(),
            RcsReceiveOutcome::UnmatchedOutgoing
        );
        let conn = encrypted_connection(&gateway_config);
        capture_snapshot = Some((
            conn.query_row("SELECT COUNT(*) FROM messages", [], |row| row.get::<_, i64>(0)).unwrap(),
            conn.query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get::<_, i64>(0)).unwrap(),
            conn.query_row(
                "SELECT message_id FROM rcs_message_identities WHERE google_message_id='gm-cap-0' AND google_conversation_id='conversation-local'",
                [],
                |row| row.get::<_, String>(0),
            ).unwrap(),
        ));
    }
    // Caption echo matches with tmp_id, and replay without tmp_id returns Duplicate (never UnmatchedOutgoing).
    assert_eq!(
        gateway
            .ingest_rcs_projected_record(
                target.conversation_id,
                ownership.ownership_generation,
                RcsProjectedRecord {
                    google_message_id: "gm-cap-0".into(),
                    google_conversation_id: "conversation-local".into(),
                    direction: Direction::Outgoing,
                    body: "two of them".into(),
                    sent_at_ms: Some(1_120),
                    tmp_id: Some(caption_tmp_id.clone()),
                    alternate_message_ids: vec!["gm-cap-alias".into()],
                    rcs_reported: true,
                    e2ee_reported: Some(true),
                    attachments: vec![],
                },
            )
            .unwrap(),
        if capture_first {
            RcsReceiveOutcome::Duplicate
        } else {
            RcsReceiveOutcome::OutgoingMatched
        }
    );
    if let Some((messages, outbox, identity)) = capture_snapshot {
        let conn = encrypted_connection(&gateway_config);
        assert_ne!(identity, queued.message_id.to_string());
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM messages", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            messages
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM outbox", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            outbox
        );
        assert_eq!(
            conn.query_row(
                "SELECT message_id FROM rcs_message_identities WHERE google_message_id='gm-cap-0' AND google_conversation_id='conversation-local'",
                [],
                |row| row.get::<_, String>(0),
            ).unwrap(),
            identity
        );
        let provider_key = format!(
            "rcs-media-caption-proof-provider:{}",
            serde_json::json!(["conversation-local", "gm-cap-0"])
        );
        assert_eq!(
            conn.query_row("SELECT v FROM metadata WHERE k=?", [&provider_key], |row| {
                row.get::<_, String>(0)
            })
            .unwrap(),
            caption_tmp_id
        );
    }
    assert_eq!(
        gateway
            .ingest_rcs_projected_record(
                target.conversation_id,
                ownership.ownership_generation,
                RcsProjectedRecord {
                    google_message_id: "gm-cap-conflict".into(),
                    google_conversation_id: "conversation-local".into(),
                    direction: Direction::Outgoing,
                    body: "two of them".into(),
                    sent_at_ms: Some(1_120),
                    tmp_id: Some(caption_tmp_id.clone()),
                    alternate_message_ids: vec![],
                    rcs_reported: true,
                    e2ee_reported: Some(true),
                    attachments: vec![],
                },
            )
            .unwrap(),
        RcsReceiveOutcome::Rejected(RcsReceiveCode::IdentityConflict)
    );
    if !capture_first {
        let conn = encrypted_connection(&gateway_config);
        let count_before: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        let unmatched_before: i64 = conn.query_row(
            "SELECT COALESCE((SELECT CAST(v AS INTEGER) FROM metadata WHERE k='rcs_unmatched_outgoing_count'),0)",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(
            gateway
                .route_rcs_provider_row_result(RcsProviderRow {
                    provider_row_id: 770,
                    provider_thread_id: 5,
                    provider_type: 2,
                    observed_at_ms: now_ms - 300_000,
                    transaction_id: Some(mirrored_transaction_id("gm-cap-0")),
                    addresses: vec!["peer-local".into(), "+12025550100".into()],
                    restricted: true,
                    text_only: true,
                })
                .unwrap(),
            RcsProviderRowRouteResult {
                route: RcsProviderRowRoute::DetectorRecorded,
                reason: None,
            }
        );
        for (id, text_only) in [
            ("gm-cap-alias", true),
            ("gm-cap-0", false),
            ("unrelated-text", true),
        ] {
            assert_eq!(
                gateway
                    .route_rcs_provider_row(RcsProviderRow {
                        provider_row_id: 771,
                        provider_thread_id: 5,
                        provider_type: 2,
                        observed_at_ms: now_ms - 300_000,
                        transaction_id: Some(mirrored_transaction_id(id)),
                        addresses: vec!["peer-local".into(), "+12025550100".into()],
                        restricted: true,
                        text_only,
                    })
                    .unwrap(),
                RcsProviderRowRoute::Provider
            );
        }
        conn.execute(
            "INSERT INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?,?,?,?,?)",
            rusqlite::params![gateway_config.device_id.to_string(), "caption-phone", "android-subscription-7", "caption-thread", target.conversation_id.to_string()],
        ).unwrap();
        let acquisition = gateway
            .begin_mms_acquisition(MmsAcquisitionInput {
                source: MmsSource {
                    source_generation: "caption-phone".into(),
                    subscription_id: "android-subscription-7".into(),
                    provider_message_id: "caption-provider-row".into(),
                    provider_thread_id: Some("caption-thread".into()),
                },
                direction: Direction::Outgoing,
                sender_address: None,
                recipients: vec!["peer-local".into()],
                subject: None,
                body: "two of them".into(),
                imported: false,
                observed_at_ms: now_ms - 300_000,
                provider_read: None,
                transaction_id: Some(mirrored_transaction_id("gm-cap-0")),
            })
            .unwrap();
        let captured = gateway
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap();
        assert!(captured.duplicate);
        assert_eq!(captured.message_id, queued.message_id);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM messages", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            count_before
        );
        assert_eq!(
            conn.query_row(
                "SELECT COALESCE((SELECT CAST(v AS INTEGER) FROM metadata WHERE k='rcs_unmatched_outgoing_count'),0)",
                [],
                |row| row.get::<_, i64>(0),
            ).unwrap(),
            unmatched_before
        );
        let slot_key = format!("rcs-media-caption-proof-slot:{}", queued.command_id);
        let slot_proof: String = conn
            .query_row("SELECT v FROM metadata WHERE k=?", [&slot_key], |row| {
                row.get(0)
            })
            .unwrap();
        conn.execute("UPDATE metadata SET v='wrong' WHERE k=?", [&slot_key])
            .unwrap();
        assert_eq!(
            gateway
                .route_rcs_provider_row(RcsProviderRow {
                    provider_row_id: 772,
                    provider_thread_id: 5,
                    provider_type: 2,
                    observed_at_ms: now_ms - 300_000,
                    transaction_id: Some(mirrored_transaction_id("gm-cap-0")),
                    addresses: vec!["peer-local".into(), "+12025550100".into()],
                    restricted: true,
                    text_only: true,
                })
                .unwrap(),
            RcsProviderRowRoute::Provider
        );
        conn.execute(
            "UPDATE metadata SET v=? WHERE k=?",
            rusqlite::params![slot_proof, slot_key],
        )
        .unwrap();
    }
    assert_eq!(
        gateway
            .ingest_rcs_projected_record(
                target.conversation_id,
                ownership.ownership_generation,
                RcsProjectedRecord {
                    google_message_id: "gm-cap-0".into(),
                    google_conversation_id: "conversation-local".into(),
                    direction: Direction::Outgoing,
                    body: "two of them".into(),
                    sent_at_ms: Some(1_120),
                    tmp_id: None,
                    alternate_message_ids: vec![],
                    rcs_reported: true,
                    e2ee_reported: Some(true),
                    attachments: vec![],
                },
            )
            .unwrap(),
        RcsReceiveOutcome::Duplicate
    );
    // Outgoing command duplicate with attachments must never attach a receive manifest.
    assert!(
        gateway
            .pending_rcs_media_receive_tasks()
            .unwrap()
            .is_empty()
    );

    // Aggregate RcsMessageStatus waits for BOTH attachments AND caption.
    for index in 0..2 {
        assert_eq!(
            gateway
                .apply_rcs_projected_status(
                    target.conversation_id,
                    ownership.ownership_generation,
                    RcsStatusApplication {
                        google_message_id: format!("gm-att-{index}"),
                        google_conversation_id: "conversation-local".into(),
                        tmp_id: None,
                        status: RcsProjectedStatus::Sent,
                    },
                )
                .unwrap(),
            RcsReceiveOutcome::StatusApplied
        );
    }
    assert_eq!(gateway.rcs_message_status(queued.message_id).unwrap(), None);
    assert_eq!(
        gateway
            .apply_rcs_projected_status(
                target.conversation_id,
                ownership.ownership_generation,
                RcsStatusApplication {
                    google_message_id: "gm-cap-0".into(),
                    google_conversation_id: "conversation-local".into(),
                    tmp_id: None,
                    status: RcsProjectedStatus::Sent,
                },
            )
            .unwrap(),
        RcsReceiveOutcome::StatusApplied
    );
    assert_eq!(
        gateway
            .rcs_message_status(queued.message_id)
            .unwrap()
            .unwrap()
            .status,
        RcsMessageStatus::Sent
    );
    server.upload(&gateway);
    server.sync(&sender);
    assert_eq!(
        sender
            .rcs_message_status(queued.message_id)
            .unwrap()
            .unwrap()
            .status,
        RcsMessageStatus::Sent
    );
    for gm_id in ["gm-att-0", "gm-att-1"] {
        gateway
            .apply_rcs_projected_status(
                target.conversation_id,
                ownership.ownership_generation,
                RcsStatusApplication {
                    google_message_id: gm_id.into(),
                    google_conversation_id: "conversation-local".into(),
                    tmp_id: None,
                    status: RcsProjectedStatus::Delivered,
                },
            )
            .unwrap();
    }
    assert_eq!(
        gateway
            .rcs_message_status(queued.message_id)
            .unwrap()
            .unwrap()
            .status,
        RcsMessageStatus::Sent,
        "aggregate Delivered waits for caption Delivered"
    );
    assert_eq!(
        gateway
            .apply_rcs_projected_status(
                target.conversation_id,
                ownership.ownership_generation,
                RcsStatusApplication {
                    google_message_id: "gm-cap-0".into(),
                    google_conversation_id: "conversation-local".into(),
                    tmp_id: None,
                    status: RcsProjectedStatus::Delivered,
                },
            )
            .unwrap(),
        RcsReceiveOutcome::StatusApplied
    );
    assert_eq!(
        gateway
            .rcs_message_status(queued.message_id)
            .unwrap()
            .unwrap()
            .status,
        RcsMessageStatus::Delivered
    );

    // No synthetic RcsMediaState with attachment_index >= attachments.len() (2) is ever emitted.
    let synthetic_count: i64 = encrypted_connection(&gateway_config)
        .query_row(
            "SELECT COUNT(*) FROM rcs_media_send_status WHERE message_id=? AND attachment_index>=2",
            [queued.message_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(synthetic_count, 0);
}

#[test]
fn media_caption_refused_on_heic_and_pre_attempt_cancellation() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let sender_config = config(&directory, "refuse-sender", &vault);
    let gateway_config = config(&directory, "refuse-gateway", &vault);
    let sender = unlocked(&sender_config, &vault);
    let gateway = unlocked(&gateway_config, &vault);
    gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1, 1_000)
        .unwrap();
    gateway.publish_send_cancellation_capability(true).unwrap();
    let current = observation("peer-local", 1);

    let target = sender
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "peer-local".into(),
            body: "hi".into(),
            provider_message_id: Some("provider-hi".into()),
            imported: true,
        })
        .unwrap();
    let mut server = Server::default();
    server.upload(&gateway);
    server.sync(&sender);

    // 1. HEIC attachment + caption: materialization refuses both attachment and caption.
    let heic_path = directory.path().join("photo.heic");
    fs::write(&heic_path, vec![2_u8; 256]).unwrap();
    let heic_id = sender
        .prepare_attachment(&heic_path, "image/heic", "photo.heic")
        .unwrap()
        .attachment_id;
    let draft = sender
        .create_compose_draft(Some(target.conversation_id))
        .unwrap();
    let draft = sender
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "heic caption".into(),
                recipients: vec!["peer-local".into()],
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: gateway_config.device_id,
                    subscription_id: "android-subscription-7".into(),
                }),
                attachment_ids: vec![heic_id],
            },
        )
        .unwrap();
    let heic_queued = sender
        .send_compose_draft(draft.draft_id, draft.revision)
        .unwrap();

    // 2. PNG attachment + caption: pre-attempt cancellation refuses caption.
    let png_path = directory.path().join("photo.png");
    fs::write(&png_path, vec![3_u8; 256]).unwrap();
    let png_id = sender
        .prepare_attachment(&png_path, "image/png", "photo.png")
        .unwrap()
        .attachment_id;
    let draft2 = sender
        .create_compose_draft(Some(target.conversation_id))
        .unwrap();
    let draft2 = sender
        .save_compose_draft(
            draft2.draft_id,
            draft2.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "cancelled caption".into(),
                recipients: vec!["peer-local".into()],
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: gateway_config.device_id,
                    subscription_id: "android-subscription-7".into(),
                }),
                attachment_ids: vec![png_id],
            },
        )
        .unwrap();
    let cancel_queued = sender
        .send_compose_draft(draft2.draft_id, draft2.revision)
        .unwrap();

    let mut objects = crate::c4_media::Objects::default();
    assert_eq!(objects.upload_all(&sender), 2);
    server.upload(&sender);
    server.sync(&gateway);
    for (position, download) in gateway.pending_downloads().unwrap().iter().enumerate() {
        let path = directory.path().join(format!("dl-{position}.bin"));
        objects.download_to(download, &path);
        gateway
            .install_downloaded_attachment(download.attachment_id, &path)
            .unwrap();
    }
    assert!(matches!(
        gateway.verify_rcs_mapping(&current, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));

    // Materialize both commands via pending_rcs_media_commands.
    let pending = gateway.pending_rcs_media_commands(1_000).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].command_id, cancel_queued.command_id);

    // HEIC caption is already refused.
    let heic_caption_state: String = encrypted_connection(&gateway_config)
        .query_row(
            "SELECT state FROM rcs_media_caption_ledger WHERE command_id=?",
            [heic_queued.command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(heic_caption_state, "refused");
    assert!(
        !gateway
            .has_pending_rcs_media_caption(heic_queued.command_id)
            .unwrap()
    );

    // Pre-attempt cancel the PNG command -> confirmed cancellation refuses its caption too.
    sender
        .request_send_cancellation(cancel_queued.message_id)
        .unwrap();
    server.upload(&sender);
    server.sync(&gateway);
    assert!(gateway.process_pending_send_cancellations().unwrap());
    let cancel_caption_state: String = encrypted_connection(&gateway_config)
        .query_row(
            "SELECT state FROM rcs_media_caption_ledger WHERE command_id=?",
            [cancel_queued.command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cancel_caption_state, "refused");
    assert!(
        !gateway
            .has_pending_rcs_media_caption(cancel_queued.command_id)
            .unwrap()
    );
}

fn setup_media_caption_command(
    directory: &tempfile::TempDir,
    vault: &Vault,
    prefix: &str,
    attachment_count: usize,
    caption: &str,
) -> (
    ClientConfig,
    ClientConfig,
    Client,
    Client,
    Server,
    ConversationId,
    QueuedSend,
    RcsMappingObservation,
    u64,
) {
    let sender_config = config(directory, &format!("{prefix}-sender"), vault);
    let gateway_config = config(directory, &format!("{prefix}-gateway"), vault);
    let sender = unlocked(&sender_config, vault);
    let gateway = unlocked(&gateway_config, vault);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    gateway
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1, 1_000)
        .unwrap();
    gateway
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: gateway_config.device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now_ms,
                capability_revision: 2,
                feature_bits: 1,
                linked_since_ms: Some(now_ms),
            },
            &[],
            now_ms,
        )
        .unwrap();
    let current = observation("peer-local", 1);

    let target = sender
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "peer-local".into(),
            body: "seed".into(),
            provider_message_id: Some(format!("provider-{prefix}")),
            imported: true,
        })
        .unwrap();
    let mut attachment_ids = Vec::with_capacity(attachment_count);
    for idx in 0..attachment_count {
        let name = format!("{prefix}-img-{idx}.png");
        let path = directory.path().join(&name);
        fs::write(&path, vec![(idx + 1) as u8; 256]).unwrap();
        let id = sender
            .prepare_attachment(&path, "image/png", &name)
            .unwrap()
            .attachment_id;
        attachment_ids.push(id);
    }
    let draft = sender
        .create_compose_draft(Some(target.conversation_id))
        .unwrap();
    let draft = sender
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: caption.into(),
                recipients: vec!["peer-local".into()],
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: gateway_config.device_id,
                    subscription_id: "android-subscription-7".into(),
                }),
                attachment_ids,
            },
        )
        .unwrap();
    let queued = sender
        .send_compose_draft(draft.draft_id, draft.revision)
        .unwrap();

    let mut objects = crate::c4_media::Objects::default();
    assert_eq!(objects.upload_all(&sender), attachment_count);
    let mut server = Server::default();
    server.upload(&sender);
    server.sync(&gateway);
    for (position, download) in gateway.pending_downloads().unwrap().iter().enumerate() {
        let path = directory.path().join(format!("{prefix}-dl-{position}.bin"));
        objects.download_to(download, &path);
        gateway
            .install_downloaded_attachment(download.attachment_id, &path)
            .unwrap();
    }
    assert!(matches!(
        gateway.verify_rcs_mapping(&current, 1_000).unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    let ownership = gateway
        .begin_rcs_link_ownership(target.conversation_id, 0)
        .unwrap();
    let send_obs = observation("peer-local", 2);
    assert!(matches!(
        gateway
            .verify_rcs_send_mapping(&send_obs, queued.command_id, 1_000)
            .unwrap(),
        RcsMappingOutcome::Mapped(_)
    ));
    assert_eq!(gateway.pending_rcs_media_commands(1_000).unwrap().len(), 1);
    (
        sender_config,
        gateway_config,
        sender,
        gateway,
        server,
        target.conversation_id,
        queued,
        send_obs,
        ownership.ownership_generation,
    )
}

#[test]
fn unmapped_ledgered_media_is_not_a_text_probe_but_pending_media_remains_visible() {
    for terminal in [false, true] {
        let directory = tempfile::TempDir::new().unwrap();
        let vault = Vault::new();
        let (_, gateway_config, _, gateway, _, conversation, queued, send_obs, _) =
            setup_media_caption_command(&directory, &vault, "unmapped-media", 1, "");
        if terminal {
            accept_media_slot(&gateway, queued.command_id, 0, &send_obs, 1_000);
        }
        encrypted_connection(&gateway_config)
            .execute(
                "UPDATE rcs_conversation_mappings SET invalidated_at_ms=1 WHERE peppy_conversation_id=?",
                [conversation.to_string()],
            )
            .unwrap();
        assert!(
            !gateway
                .pending_native_rcs_commands()
                .unwrap()
                .iter()
                .any(|candidate| candidate.command_id == queued.command_id)
        );
        assert_eq!(
            gateway
                .pending_rcs_media_commands(1_000)
                .unwrap()
                .iter()
                .any(|candidate| candidate.command_id == queued.command_id),
            !terminal
        );
    }
}

fn accept_media_slot(
    gateway: &Client,
    command_id: CommandId,
    index: u32,
    send_obs: &RcsMappingObservation,
    now_ms: i64,
) -> String {
    gateway.mark_rcs_media_uploading(command_id, index).unwrap();
    let reference = serde_json::json!({
        "media_id": format!("media-{index}"),
        "key": format!("{}=", "A".repeat(43)),
        "mime": "image/png",
        "size": 256,
        "name": format!("img-{index}.png"),
    })
    .to_string();
    gateway
        .mark_rcs_media_reference_ready(command_id, index, &reference, now_ms)
        .unwrap();
    let prep = gateway
        .prepare_native_rcs_media_send(command_id, index, now_ms)
        .unwrap();
    let proj = gateway
        .begin_native_rcs_send(prep, send_obs, now_ms)
        .unwrap();
    gateway.record_rcs_media_commit(command_id, index).unwrap();
    gateway
        .record_rcs_media_outcome(command_id, index, "ok")
        .unwrap();
    proj.tmp_id
}

#[test]
fn committed_refused_caption_failed_status_survives_late_attachment_delivered_and_read() {
    for refusal_code in ["rejected", "members_changed"] {
        let directory = tempfile::TempDir::new().unwrap();
        let vault = Vault::new();
        let (
            _sender_config,
            _gateway_config,
            _sender,
            gateway,
            _server,
            conversation_id,
            queued,
            send_obs,
            generation,
        ) = setup_media_caption_command(
            &directory,
            &vault,
            &format!("b1-{refusal_code}"),
            1,
            "caption to refuse",
        );

        let att_tmp_id = accept_media_slot(&gateway, queued.command_id, 0, &send_obs, 1_000);
        assert!(
            gateway
                .has_pending_rcs_media_caption(queued.command_id)
                .unwrap()
        );

        // Ingest attachment 0 echo.
        assert_eq!(
            gateway
                .ingest_rcs_projected_record(
                    conversation_id,
                    generation,
                    RcsProjectedRecord {
                        google_message_id: "gm-att-0".into(),
                        google_conversation_id: "conversation-local".into(),
                        direction: Direction::Outgoing,
                        body: String::new(),
                        sent_at_ms: Some(1_010),
                        tmp_id: Some(att_tmp_id),
                        alternate_message_ids: vec![],
                        rcs_reported: true,
                        e2ee_reported: Some(true),
                        attachments: vec![RcsIncomingAttachment {
                            original_index: 0,
                            media_type: "image/png".into(),
                            display_name: "img-0.png".into(),
                            plaintext_bytes: 256,
                            too_large: false,
                            media_ref: "ref-0".into(),
                        }],
                    },
                )
                .unwrap(),
            RcsReceiveOutcome::OutgoingMatched
        );

        // Refuse caption after attachment 0 was accepted -> emits RcsMessageStatus::Failed.
        let cap_prep = gateway
            .prepare_native_rcs_media_caption_send(queued.command_id, 1_020)
            .unwrap();
        gateway
            .begin_native_rcs_send(cap_prep, &send_obs, 1_020)
            .unwrap();
        gateway
            .record_rcs_media_caption_commit(queued.command_id)
            .unwrap();
        gateway
            .record_rcs_media_caption_outcome(queued.command_id, refusal_code, 1_030)
            .unwrap();
        assert_eq!(
            gateway
                .rcs_message_status(queued.message_id)
                .unwrap()
                .unwrap()
                .status,
            RcsMessageStatus::Failed,
            "refusal {refusal_code} must emit Failed"
        );

        // Late attachment Delivered and Read echoes must NEVER overwrite Failed.
        for status in [
            RcsProjectedStatus::Sent,
            RcsProjectedStatus::Delivered,
            RcsProjectedStatus::Read,
        ] {
            gateway
                .apply_rcs_projected_status(
                    conversation_id,
                    generation,
                    RcsStatusApplication {
                        google_message_id: "gm-att-0".into(),
                        google_conversation_id: "conversation-local".into(),
                        tmp_id: None,
                        status,
                    },
                )
                .unwrap();
            assert_eq!(
                gateway
                    .rcs_message_status(queued.message_id)
                    .unwrap()
                    .unwrap()
                    .status,
                RcsMessageStatus::Failed,
                "attachment {status:?} must not overwrite Failed when caption is Refused ({refusal_code})"
            );
        }
    }
}

#[test]
fn accepted_attachment_failed_echo_transitions_ledger_and_refuses_pending_caption() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let (
        _sender_config,
        gateway_config,
        _sender,
        gateway,
        _server,
        conversation_id,
        queued,
        send_obs,
        generation,
    ) = setup_media_caption_command(&directory, &vault, "b2-failed-echo", 1, "orphan guard");

    let att_tmp_id = accept_media_slot(&gateway, queued.command_id, 0, &send_obs, 1_000);
    assert!(
        gateway
            .has_pending_rcs_media_caption(queued.command_id)
            .unwrap()
    );

    assert_eq!(
        gateway
            .ingest_rcs_projected_record(
                conversation_id,
                generation,
                RcsProjectedRecord {
                    google_message_id: "gm-att-0".into(),
                    google_conversation_id: "conversation-local".into(),
                    direction: Direction::Outgoing,
                    body: String::new(),
                    sent_at_ms: Some(1_010),
                    tmp_id: Some(att_tmp_id),
                    alternate_message_ids: vec![],
                    rcs_reported: true,
                    e2ee_reported: Some(true),
                    attachments: vec![RcsIncomingAttachment {
                        original_index: 0,
                        media_type: "image/png".into(),
                        display_name: "img-0.png".into(),
                        plaintext_bytes: 256,
                        too_large: false,
                        media_ref: "ref-0".into(),
                    }],
                },
            )
            .unwrap(),
        RcsReceiveOutcome::OutgoingMatched
    );

    assert_eq!(
        gateway
            .apply_rcs_projected_status(
                conversation_id,
                generation,
                RcsStatusApplication {
                    google_message_id: "gm-att-0".into(),
                    google_conversation_id: "conversation-local".into(),
                    tmp_id: None,
                    status: RcsProjectedStatus::Failed,
                },
            )
            .unwrap(),
        RcsReceiveOutcome::StatusApplied
    );

    assert!(
        !gateway
            .has_pending_rcs_media_caption(queued.command_id)
            .unwrap()
    );
    let conn = encrypted_connection(&gateway_config);
    let ledger_state: String = conn
        .query_row(
            "SELECT state FROM rcs_media_send_ledger WHERE command_id=? AND attachment_index=0",
            [queued.command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(ledger_state, "outcome_unknown");
    let send_status: String = conn
        .query_row(
            "SELECT state FROM rcs_media_send_status WHERE message_id=? AND attachment_index=0",
            [queued.message_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(send_status, "send_failed");
    let caption_state: String = conn
        .query_row(
            "SELECT state FROM rcs_media_caption_ledger WHERE command_id=?",
            [queued.command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(caption_state, "refused");
}

#[test]
fn retiring_media_command_with_accepted_attachment_refuses_pending_caption_and_emits_failed() {
    // 1. Epoch cutover (`activate_epoch`) while attachment 0 is accepted and caption is pending.
    {
        let directory = tempfile::TempDir::new().unwrap();
        let vault = Vault::new();
        let (
            _sender_config,
            gateway_config,
            sender,
            gateway,
            mut server,
            _conversation_id,
            queued,
            send_obs,
            _generation,
        ) = setup_media_caption_command(&directory, &vault, "b3-epoch", 1, "epoch caption");

        accept_media_slot(&gateway, queued.command_id, 0, &send_obs, 1_000);
        assert!(
            gateway
                .has_pending_rcs_media_caption(queued.command_id)
                .unwrap()
        );

        let epoch_two = Vault::epoch(vault.id, 2);
        gateway
            .unlock(&epoch_two.profile, &epoch_two.header, PASSPHRASE)
            .unwrap();
        gateway.activate_epoch(2).unwrap();

        assert!(
            !gateway
                .has_pending_rcs_media_caption(queued.command_id)
                .unwrap()
        );
        let caption_state: String = encrypted_connection(&gateway_config)
            .query_row(
                "SELECT state FROM rcs_media_caption_ledger WHERE command_id=?",
                [queued.command_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(caption_state, "refused");
        let status = gateway
            .rcs_message_status(queued.message_id)
            .unwrap()
            .expect("activate_epoch must emit RcsMessageStatus::Failed");
        assert_eq!(status.status, RcsMessageStatus::Failed);
        assert!(status.rcs_reported);

        sender
            .unlock(&epoch_two.profile, &epoch_two.header, PASSPHRASE)
            .unwrap();
        sender.activate_epoch(2).unwrap();
        server.upload(&gateway);
        server.sync(&sender);
        assert_eq!(
            sender
                .rcs_message_status(queued.message_id)
                .unwrap()
                .unwrap()
                .status,
            RcsMessageStatus::Failed
        );
    }

    // 2. Producer revocation (`retire_unattempted_commands_from_producers`) while attachment 0
    //    is accepted and caption is pending.
    {
        let directory = tempfile::TempDir::new().unwrap();
        let vault = Vault::new();
        let (
            sender_config,
            gateway_config,
            sender,
            gateway,
            mut server,
            _conversation_id,
            queued,
            send_obs,
            _generation,
        ) = setup_media_caption_command(&directory, &vault, "b3-revoke", 1, "revoked caption");

        accept_media_slot(&gateway, queued.command_id, 0, &send_obs, 1_000);
        assert!(
            gateway
                .has_pending_rcs_media_caption(queued.command_id)
                .unwrap()
        );

        let retired = gateway
            .retire_unattempted_commands_from_producers(&[sender_config.device_id])
            .unwrap();
        assert_eq!(retired, 1);
        assert!(
            !gateway
                .has_pending_rcs_media_caption(queued.command_id)
                .unwrap()
        );
        let caption_state: String = encrypted_connection(&gateway_config)
            .query_row(
                "SELECT state FROM rcs_media_caption_ledger WHERE command_id=?",
                [queued.command_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(caption_state, "refused");
        let status = gateway
            .rcs_message_status(queued.message_id)
            .unwrap()
            .expect("producer revocation must emit RcsMessageStatus::Failed");
        assert_eq!(status.status, RcsMessageStatus::Failed);
        assert!(status.rcs_reported);

        server.upload(&gateway);
        server.sync(&sender);
        assert_eq!(
            sender
                .rcs_message_status(queued.message_id)
                .unwrap()
                .unwrap()
                .status,
            RcsMessageStatus::Failed
        );
    }
}

#[test]
fn multi_attachment_members_changed_after_accepted_attachment_refuses_caption_and_emits_failed() {
    // 1. `record_rcs_media_outcome` path: Attachment 0 accepted, Attachment 1 hits members_changed.
    {
        let directory = tempfile::TempDir::new().unwrap();
        let vault = Vault::new();
        let (
            _sender_config,
            gateway_config,
            sender,
            gateway,
            mut server,
            _conversation_id,
            queued,
            send_obs,
            _generation,
        ) = setup_media_caption_command(&directory, &vault, "i2-outcome", 2, "multi caption");

        accept_media_slot(&gateway, queued.command_id, 0, &send_obs, 1_000);
        gateway
            .mark_rcs_media_uploading(queued.command_id, 1)
            .unwrap();
        gateway
            .record_rcs_media_outcome(queued.command_id, 1, "members_changed")
            .unwrap();

        let caption_state: String = encrypted_connection(&gateway_config)
            .query_row(
                "SELECT state FROM rcs_media_caption_ledger WHERE command_id=?",
                [queued.command_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(caption_state, "refused");
        assert!(
            !gateway
                .has_pending_rcs_media_caption(queued.command_id)
                .unwrap()
        );
        let status = gateway
            .rcs_message_status(queued.message_id)
            .unwrap()
            .expect("members_changed after accepted attachment must emit RcsMessageStatus::Failed");
        assert_eq!(status.status, RcsMessageStatus::Failed);
        assert!(status.rcs_reported);

        server.upload(&gateway);
        server.sync(&sender);
        assert_eq!(
            sender
                .rcs_message_status(queued.message_id)
                .unwrap()
                .unwrap()
                .status,
            RcsMessageStatus::Failed
        );
    }

    // 2. Group refusal at either attachment admission or caption commit.
    for caption_commit in [false, true] {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use sha2::{Digest, Sha256};

        let directory = tempfile::TempDir::new().unwrap();
        let vault = Vault::new();
        let sender_config = config(&directory, "i2-group-sender", &vault);
        let gateway_config = config(&directory, "i2-group-gateway", &vault);
        let sender = unlocked(&sender_config, &vault);
        let gateway = unlocked(&gateway_config, &vault);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let self_num = "+14155550100";
        let alex = "+14155552671";
        let sam = "+14155552672";
        let lee = "+14155552673";
        let google_group_id = "g-media-i2";

        let group_digest = |members: &[&str]| -> String {
            let mut sorted = members.to_vec();
            sorted.sort_unstable();
            STANDARD.encode(Sha256::digest(sorted.join("\n").as_bytes()))
        };
        let group_participant = |number: &str, is_self: bool| {
            serde_json::json!({
                "participant_id": format!("p-{number}"),
                "identifier_type": 1,
                "raw_number": number,
                "formatted_number": number,
                "participant_id_present": true,
                "number_present": true,
                "visible": true,
                "self": is_self,
                "canonical_address": number,
                "canonical_address_present": true,
                "display_name": "",
            })
        };
        let group_snapshot = |members: &[&str], rev: u64| -> String {
            let mut participants = vec![group_participant(self_num, true)];
            participants.extend(members.iter().map(|m| group_participant(m, false)));
            serde_json::json!({
                "code": "conversation_candidate_snapshot",
                "snapshot_token": format!("1:2:{rev}"),
                "generation": 1,
                "stream_epoch": 2,
                "revision": rev,
                "run_incarnation": "run",
                "pairing_evidence_id": "pairing",
                "complete": true,
                "conversations": [{
                    "google_conversation_id": google_group_id,
                    "conversation_type": 2,
                    "conversation_status": 1,
                    "classification": "eligible",
                    "group": true,
                    "visible_non_self_count": members.len(),
                    "last_message_ms": now,
                    "participants": participants,
                    "name": "Group I2",
                    "is_group_chat": true,
                    "read_only": false,
                    "invisible_participant_count": 0,
                    "member_digest": group_digest(members),
                }],
            })
            .to_string()
        };
        let group_obs = |members: &[&str], rev: u64| -> RcsMappingObservation {
            let mut obs = observation(alex, rev);
            obs.google_conversation_id = google_group_id.into();
            obs.selected_sim_own_identity = self_num.into();
            obs.carrier_binding.own_number_raw = self_num.into();
            obs.carrier_binding.route_observed_at_ms = now;
            obs.outgoing.own_identity_raw = self_num.into();
            obs.native_evidence.settings_observed_at_ms = now;
            obs.native_evidence.settings_validated_at_ms = now;
            obs.native_evidence.conversation_observed_at_ms = now;
            obs.native_evidence.current_settings_sims[0].own_identity_raw = self_num.into();
            obs.observed_at_ms = now;
            obs.participants = std::iter::once(RcsParticipantObservation {
                identity: self_num.into(),
                google_participant_id: "p-self".into(),
                identifier_type: 1,
                is_visible: true,
                is_me: true,
            })
            .chain(members.iter().map(|m| RcsParticipantObservation {
                identity: (*m).into(),
                google_participant_id: format!("p-{m}"),
                identifier_type: 1,
                is_visible: true,
                is_me: false,
            }))
            .collect();
            obs
        };

        let book = serde_json::json!({
            "schema_version": 1,
            "book": {
                "id": "group-region-i2",
                "owner_device_id": gateway_config.device_id.to_string(),
                "generation": "1",
                "state": "active",
                "region": "US"
            },
            "contacts": []
        });
        gateway.capture_contact_book(&book.to_string()).unwrap();
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1, now)
            .unwrap();
        gateway
            .verify_rcs_mapping(&group_obs(&[alex, sam], 1), now)
            .unwrap();

        let mut attachment_ids = Vec::new();
        for idx in 0..2 {
            let path = directory.path().join(format!("grp-{idx}.png"));
            fs::write(&path, vec![(idx + 3) as u8; 256]).unwrap();
            attachment_ids.push(
                sender
                    .prepare_attachment(&path, "image/png", &format!("grp-{idx}.png"))
                    .unwrap()
                    .attachment_id,
            );
        }
        let draft = sender
            .save_new_compose_draft(ComposeDraftUpdate {
                group_name: None,
                text: "group media caption".into(),
                recipients: vec![alex.into(), sam.into()],
                attachment_ids,
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: gateway_config.device_id,
                    subscription_id: "android-subscription-7".into(),
                }),
            })
            .unwrap();
        let queued = sender
            .send_compose_draft_for_group(
                draft.draft_id,
                draft.revision,
                GroupDraftSend {
                    group_name: Some("Group I2".into()),
                    expected_member_revision: None,
                    group_create_confirm_duplicate: false,
                },
            )
            .unwrap();

        let mut objects = crate::c4_media::Objects::default();
        assert_eq!(objects.upload_all(&sender), 2);
        let mut server = Server::default();
        server.upload(&sender);
        server.sync(&gateway);
        for (pos, download) in gateway.pending_downloads().unwrap().iter().enumerate() {
            let path = directory.path().join(format!("grp-dl-{pos}.bin"));
            objects.download_to(download, &path);
            gateway
                .install_downloaded_attachment(download.attachment_id, &path)
                .unwrap();
        }
        let ingest = gateway
            .ingest_group_candidates(&group_snapshot(&[alex, sam], 1), now)
            .unwrap();
        assert_eq!(ingest.linked, 1);

        // Materialize and accept attachment 0.
        assert_eq!(gateway.pending_rcs_media_commands(now).unwrap().len(), 1);
        let obs_initial = group_obs(&[alex, sam], 1);
        accept_media_slot(&gateway, queued.command_id, 0, &obs_initial, now);

        if caption_commit {
            accept_media_slot(&gateway, queued.command_id, 1, &obs_initial, now);
            let prep = gateway
                .prepare_native_rcs_media_caption_send(queued.command_id, now)
                .unwrap();
            gateway
                .begin_native_rcs_send(prep, &obs_initial, now)
                .unwrap();
            gateway
                .record_rcs_media_caption_commit(queued.command_id)
                .unwrap();
            gateway
                .record_rcs_media_caption_outcome(queued.command_id, "members_changed", now)
                .unwrap();
        } else {
            // Observe a changed group roster while admitting attachment 1.
            gateway
                .mark_rcs_media_uploading(queued.command_id, 1)
                .unwrap();
            let ref1 = serde_json::json!({
                "media_id": "media-grp-1",
                "key": STANDARD.encode([8_u8; 32]),
                "mime": "image/png",
                "size": 256,
                "name": "grp-1.png",
            })
            .to_string();
            gateway
                .mark_rcs_media_reference_ready(queued.command_id, 1, &ref1, now)
                .unwrap();
            let prep1 = gateway
                .prepare_native_rcs_media_send(queued.command_id, 1, now)
                .unwrap();
            let obs_changed = group_obs(&[alex, sam, lee], 1);
            let begin_result = gateway.begin_native_rcs_send(prep1, &obs_changed, now);
            assert!(
                matches!(begin_result, Err(Error::GroupMembersChanged)),
                "expected GroupMembersChanged, got {begin_result:?}"
            );
        }

        let caption_state: String = encrypted_connection(&gateway_config)
            .query_row(
                "SELECT state FROM rcs_media_caption_ledger WHERE command_id=?",
                [queued.command_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(caption_state, "refused");
        let status = gateway
            .rcs_message_status(queued.message_id)
            .unwrap()
            .expect("GroupObservationCheck::MembersChanged after accepted slot must emit Failed");
        assert_eq!(status.status, RcsMessageStatus::Failed);
        assert!(status.rcs_reported);
        let mapping_state: String = encrypted_connection(&gateway_config)
            .query_row(
                "SELECT state FROM rcs_group_mapping WHERE google_conversation_id=?",
                [google_group_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(mapping_state, "paused");
    }
}

#[test]
fn duplicate_incoming_record_with_attachments_against_outgoing_command_creates_no_receive_rows() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let (
        _sender_config,
        gateway_config,
        _sender,
        gateway,
        _server,
        conversation_id,
        queued,
        send_obs,
        generation,
    ) = setup_media_caption_command(&directory, &vault, "m2-dup-out", 1, "outgoing msg");

    let att_tmp_id = accept_media_slot(&gateway, queued.command_id, 0, &send_obs, 1_000);
    assert_eq!(
        gateway
            .ingest_rcs_projected_record(
                conversation_id,
                generation,
                RcsProjectedRecord {
                    google_message_id: "gm-out-0".into(),
                    google_conversation_id: "conversation-local".into(),
                    direction: Direction::Outgoing,
                    body: String::new(),
                    sent_at_ms: Some(1_010),
                    tmp_id: Some(att_tmp_id),
                    alternate_message_ids: vec![],
                    rcs_reported: true,
                    e2ee_reported: Some(true),
                    attachments: vec![RcsIncomingAttachment {
                        original_index: 0,
                        media_type: "image/png".into(),
                        display_name: "img-0.png".into(),
                        plaintext_bytes: 256,
                        too_large: false,
                        media_ref: "ref-out-0".into(),
                    }],
                },
            )
            .unwrap(),
        RcsReceiveOutcome::OutgoingMatched
    );

    // Duplicate Incoming record carrying non-empty attachments targeting the outgoing command's
    // google_message_id must NOT create any rcs_media_receive rows or receive tasks.
    assert_eq!(
        gateway
            .ingest_rcs_projected_record(
                conversation_id,
                generation,
                RcsProjectedRecord {
                    google_message_id: "gm-out-0".into(),
                    google_conversation_id: "conversation-local".into(),
                    direction: Direction::Incoming,
                    body: String::new(),
                    sent_at_ms: Some(1_010),
                    tmp_id: None,
                    alternate_message_ids: vec![],
                    rcs_reported: true,
                    e2ee_reported: Some(true),
                    attachments: vec![RcsIncomingAttachment {
                        original_index: 0,
                        media_type: "image/jpeg".into(),
                        display_name: "spoofed.jpg".into(),
                        plaintext_bytes: 1_024,
                        too_large: false,
                        media_ref: r#"{"media_id":"spoofed-receive"}"#.into(),
                    }],
                },
            )
            .unwrap(),
        RcsReceiveOutcome::Duplicate
    );
    assert!(
        gateway
            .pending_rcs_media_receive_tasks()
            .unwrap()
            .is_empty()
    );
    let receive_rows: i64 = encrypted_connection(&gateway_config)
        .query_row(
            "SELECT COUNT(*) FROM rcs_media_receive WHERE message_id=?",
            [queued.message_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(receive_rows, 0);
}
