//! End-to-end group sends (M4 C4e): desktop send, command sync to the gateway, gateway auto-routing
//! (D5) through create, ingest, and the native RCS pipeline. Two real clients share one vault and
//! exchange commands through the mock server, exactly as sender and gateway devices do.
#[path = "common/mod.rs"]
mod common;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use common::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const GOOGLE: &str = "g-weekend";
// Valid numbers: provider-row routing canonicalises with libphonenumber.
const SELF: &str = "+14155550100";
const ALEX: &str = "+14155552671";
const SAM: &str = "+14155552672";
const LEE: &str = "+14155552673";
const SUBSCRIPTION: &str = "android-subscription-7";

#[test]
fn former_owner_holds_pretransfer_native_reaction() {
    group_reaction_attempt(true, false);
}

#[test]
fn current_owner_permits_native_group_reaction() {
    group_reaction_attempt(false, false);
}

#[test]
fn former_owner_holds_reaction_with_mismatched_request_conversation() {
    group_reaction_attempt(true, true);
}

fn group_reaction_attempt(transfer: bool, mismatched_request: bool) {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let a_config = config(&directory, "reaction-former", &vault);
    let b_config = config(&directory, "reaction-holder", &vault);
    let a = unlocked(&a_config, &vault);
    let b = unlocked(&b_config, &vault);
    let desktop = unlocked(&config(&directory, "reaction-desktop", &vault), &vault);
    let mut server = Server::default();
    let now = now_ms();
    a.record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
        .unwrap();
    gateway_connection(&a_config.database_path)
        .execute(
            "INSERT INTO metadata(k,v) VALUES('rcs_mapping_context_v1',?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            [json!({"link_generation": 1, "session_generation": 1, "context_revision": 1, "link_state": 0}).to_string()],
        )
        .unwrap();
    a.publish_reaction_capability(true).unwrap();
    let original = snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]);
    a.ingest_group_candidates(&original, now).unwrap();
    let context = a.rcs_receive_context(GOOGLE).unwrap().unwrap();
    a.ingest_rcs_receive_observation(
        context.conversation_id,
        context.ownership_generation,
        RcsProjectedRecord {
            google_message_id: "reaction-message".into(),
            google_conversation_id: GOOGLE.into(),
            direction: Direction::Incoming,
            body: "hello".into(),
            sent_at_ms: Some(now),
            tmp_id: None,
            rcs_reported: true,
            e2ee_reported: None,
            alternate_message_ids: Vec::new(),
            attachments: Vec::new(),
        },
        Some(RcsGroupSender::Address(ALEX.into())),
        RcsObservationProvenance::Live,
    )
    .unwrap();
    server.upload(&a);
    server.sync(&desktop);
    server.sync(&b);
    let message = desktop
        .latest_message(context.conversation_id)
        .unwrap()
        .unwrap();
    let submitted = desktop
        .react_to_message(
            message.payload.record.message_id,
            Some("👍".into()),
            true,
            None,
        )
        .unwrap();
    assert!(submitted.accepted, "{submitted:?}");
    let request = submitted.request_id.unwrap();
    server.upload(&desktop);
    server.sync(&a);
    assert!(
        a.pending_reaction_jobs()
            .unwrap()
            .iter()
            .any(|job| job.request_id == request)
    );
    if !transfer {
        assert!(matches!(
            a.begin_reaction_attempt(request).unwrap(),
            ReactionAttemptDecision::Permit {
                google_conversation_id,
                google_message_id,
                ..
            } if google_conversation_id == GOOGLE && google_message_id == "reaction-message"
        ));
        return;
    }
    let report = b.ingest_group_candidates(&original, now + 1).unwrap();
    assert_eq!(report.linked, 1, "{report:?}");
    server.upload(&b);
    server.sync(&a);
    let db = gateway_connection(&a_config.database_path);
    let (writer, state): (String, String) = db
        .query_row(
            "SELECT link_writer_device_id,link_state FROM conversation_group_meta WHERE conversation_id=?",
            [context.conversation_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (writer, state),
        (b_config.device_id.to_string(), "live".into())
    );
    if mismatched_request {
        db.execute(
            "UPDATE reaction_requests SET conversation_id=? WHERE request_id=?",
            [ConversationId::new().to_string(), request.to_string()],
        )
        .unwrap();
    }
    let before = decrypted_outbox(&a, &vault);
    assert!(matches!(
        a.begin_reaction_attempt(request).unwrap(),
        ReactionAttemptDecision::Refused { .. }
    ));
    assert_eq!(decrypted_outbox(&a, &vault), before);
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM reaction_attempts WHERE request_id=?",
            [request.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    assert!(
        a.pending_reaction_jobs()
            .unwrap()
            .iter()
            .any(|job| job.request_id == request)
    );
}

#[cfg(feature = "test-support")]
#[test]
fn linked_reply_fixture_replays_real_group_history() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let peer = open(&config(&directory, "peer", &vault));
    peer.unlock(&vault.profile, &vault.header, PASSPHRASE)
        .unwrap();
    let gateway_id = DeviceId::new();
    let fixture = peppy_client_core::LinkedReplyFixture::new(
        &peer,
        &vault.profile,
        &vault.header,
        PASSPHRASE,
        DatabaseKey::new(&DB_KEY).unwrap(),
        directory.path().join("fixture-gateway.db"),
        gateway_id,
        Some(SELF),
    )
    .unwrap();
    let group = peer.linked_group(fixture.conversation_id).unwrap().unwrap();
    assert_eq!(group.members, [ALEX, SAM]);
    assert_eq!(group.owner_device_id, Some(gateway_id));
    assert!(
        peer.latest_message(fixture.conversation_id)
            .unwrap()
            .is_some()
    );
    assert!(fixture.pending_commands().unwrap().is_empty());
}

#[test]
fn former_gateway_cannot_publish_after_another_gateway_claims() {
    let directory = tempfile::tempdir().unwrap();
    let vault = Vault::new();
    let a_config = config(&directory, "former", &vault);
    let b_config = config(&directory, "holder", &vault);
    let a = unlocked(&a_config, &vault);
    let b = unlocked(&b_config, &vault);
    let desktop = unlocked(&config(&directory, "desktop", &vault), &vault);
    let mut server = Server::default();
    let now = now_ms();
    let original = snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]);
    a.ingest_group_candidates(&original, now).unwrap();
    let db = gateway_connection(&a_config.database_path);
    let id: String = db
        .query_row("SELECT conversation_id FROM rcs_group_mapping", [], |row| {
            row.get(0)
        })
        .unwrap();
    let conversation: ConversationId = id.parse().unwrap();
    server.upload(&a);
    server.sync(&b);
    b.ingest_group_candidates(&original, now + 1).unwrap();
    server.upload(&b);
    server.sync(&a);
    server.sync(&desktop);
    let expected = desktop.linked_group(conversation).unwrap().unwrap();
    assert_eq!(expected.owner_device_id, Some(b_config.device_id));
    let a_command = desktop
        .queue_send(sms(ConversationId::new(), "reconcile a"), route(&a_config))
        .unwrap()
        .command_id;
    let b_command = desktop
        .queue_send(sms(ConversationId::new(), "reconcile b"), route(&b_config))
        .unwrap()
        .command_id;
    server.upload(&desktop);
    server.sync(&a);
    server.sync(&b);
    let divergent = snapshot(vec![group_at(GOOGLE, &[ALEX, LEE], now)]);
    a.ingest_group_candidates(&divergent, now + 2).unwrap();
    assert!(matches!(
        a.begin_send_attempt_at(a_command, now + 3).unwrap(),
        PermitDecision::Permit(_)
    ));
    let emitted = decrypted_outbox(&a, &vault);
    assert!(
        emitted
            .iter()
            .all(|event| event["kind"] != "conversation_group_metadata"),
        "{emitted:?}"
    );
    server.upload(&a);
    server.sync(&b);
    server.upload(&b);
    server.sync(&a);
    b.ingest_group_candidates(&original, now + 3).unwrap();
    assert!(matches!(
        b.begin_send_attempt_at(b_command, now + 4).unwrap(),
        PermitDecision::Permit(_)
    ));
    let holder = b.linked_group(conversation).unwrap().unwrap();
    assert_eq!(holder.owner_device_id, Some(b_config.device_id));
    assert_eq!(holder.members, expected.members);
    assert_eq!(holder.member_revision, expected.member_revision);
    server.upload(&b);
    server.sync(&desktop);
    let actual = desktop.linked_group(conversation).unwrap().unwrap();
    assert_eq!(actual.owner_device_id, Some(b_config.device_id));
    assert_eq!(actual.members, expected.members);
    assert_eq!(actual.member_revision, expected.member_revision);
}

struct MediaTransfer {
    _directory: tempfile::TempDir,
    vault: Vault,
    a: Client,
    b: Client,
    a_config: ClientConfig,
    server: Server,
    command: CommandId,
    snapshot: String,
    now: i64,
}

impl MediaTransfer {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let vault = Vault::new();
        let a_config = config(&directory, "media-former", &vault);
        let b_config = config(&directory, "media-holder", &vault);
        let a = unlocked(&a_config, &vault);
        let b = unlocked(&b_config, &vault);
        let sender = unlocked(&config(&directory, "media-sender", &vault), &vault);
        let mut server = Server::default();
        let now = now_ms();
        a.record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
            .unwrap();
        let snapshot = snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]);
        a.ingest_group_candidates(&snapshot, now).unwrap();
        server.upload(&a);
        server.sync(&b);
        server.sync(&sender);
        let picture = directory.path().join("transfer.png");
        fs::write(
            &picture,
            [b"\x89PNG\r\n\x1a\n".as_slice(), &[1; 256]].concat(),
        )
        .unwrap();
        let attachment = sender
            .prepare_attachment(&picture, "image/png", "transfer.png")
            .unwrap();
        let draft = sender
            .save_new_compose_draft(ComposeDraftUpdate {
                group_name: None,
                text: "media".into(),
                recipients: vec![ALEX.into(), SAM.into()],
                attachment_ids: vec![attachment.attachment_id],
                route: Some(route(&a_config)),
            })
            .unwrap();
        let command = sender
            .send_compose_draft_for_group(
                draft.draft_id,
                draft.revision,
                GroupDraftSend {
                    group_name: None,
                    expected_member_revision: Some(1),
                    group_create_confirm_duplicate: false,
                },
            )
            .unwrap()
            .command_id;
        let mut objects = Objects::default();
        objects.upload_all(&sender);
        server.upload(&sender);
        server.sync(&a);
        for download in a.pending_downloads().unwrap() {
            let path = directory.path().join("media-download");
            objects.download_to(&download, &path);
            a.install_downloaded_attachment(download.attachment_id, &path)
                .unwrap();
        }
        Self {
            _directory: directory,
            vault,
            a,
            b,
            a_config,
            server,
            command,
            snapshot,
            now,
        }
    }

    fn transfer(&mut self) {
        self.b
            .ingest_group_candidates(&self.snapshot, self.now + 1)
            .unwrap();
        self.server.upload(&self.b);
        self.server.sync(&self.a);
    }
}

#[test]
fn former_owner_cannot_authorize_prelisted_group_media() {
    let mut fixture = MediaTransfer::new();
    assert!(
        fixture
            .a
            .pending_rcs_media_commands(fixture.now)
            .unwrap()
            .iter()
            .any(|c| c.command_id == fixture.command)
    );
    let attachment = fixture
        .a
        .next_rcs_media_attachment(fixture.command, fixture.now)
        .unwrap()
        .unwrap();
    fixture.transfer();
    let before = decrypted_outbox(&fixture.a, &fixture.vault);
    assert!(matches!(
        fixture
            .a
            .mark_rcs_media_uploading(fixture.command, attachment.attachment_index),
        Err(Error::InvalidRequest(GROUP_LINK_HELD_REASON))
    ));
    let state: String = gateway_connection(&fixture.a_config.database_path)
        .query_row(
            "SELECT state FROM rcs_media_send_ledger WHERE command_id=?",
            [fixture.command.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "pending");
    assert_eq!(decrypted_outbox(&fixture.a, &fixture.vault), before);
}

#[test]
fn former_owner_does_not_list_previously_materialized_group_media() {
    let mut fixture = MediaTransfer::new();
    assert!(
        fixture
            .a
            .pending_rcs_media_commands(fixture.now)
            .unwrap()
            .iter()
            .any(|c| c.command_id == fixture.command)
    );
    fixture.transfer();
    assert!(
        !fixture
            .a
            .pending_rcs_media_commands(fixture.now)
            .unwrap()
            .iter()
            .any(|c| c.command_id == fixture.command)
    );
    assert!(
        fixture
            .a
            .next_rcs_media_attachment(fixture.command, fixture.now)
            .unwrap()
            .is_none()
    );
}

#[test]
fn former_owner_does_not_reset_expired_group_media_reference() {
    let mut fixture = MediaTransfer::new();
    fixture.a.pending_rcs_media_commands(fixture.now).unwrap();
    let attachment = fixture
        .a
        .next_rcs_media_attachment(fixture.command, fixture.now)
        .unwrap()
        .unwrap();
    fixture
        .a
        .mark_rcs_media_uploading(fixture.command, attachment.attachment_index)
        .unwrap();
    let reference = json!({
        "media_id": "media",
        "key": format!("{}=", "A".repeat(43)),
        "mime": "image/png",
        "size": 264,
        "name": "transfer.png",
    })
    .to_string();
    fixture
        .a
        .mark_rcs_media_reference_ready(
            fixture.command,
            attachment.attachment_index,
            &reference,
            fixture.now,
        )
        .unwrap();
    fixture.transfer();
    assert!(
        fixture
            .a
            .next_rcs_media_attachment(fixture.command, fixture.now + 365 * 24 * 60 * 60 * 1000)
            .unwrap()
            .is_none()
    );
    let state: String = gateway_connection(&fixture.a_config.database_path)
        .query_row(
            "SELECT state FROM rcs_media_send_ledger WHERE command_id=?",
            [fixture.command.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "reference_ready");
}

#[test]
fn former_owner_does_not_discover_or_materialize_group_media() {
    let mut fixture = MediaTransfer::new();
    fixture.transfer();
    assert!(
        !fixture
            .a
            .pending_rcs_media_commands(fixture.now)
            .unwrap()
            .iter()
            .any(|c| c.command_id == fixture.command)
    );
    assert!(
        fixture
            .a
            .next_rcs_media_attachment(fixture.command, fixture.now)
            .unwrap()
            .is_none()
    );
    let count: i64 = gateway_connection(&fixture.a_config.database_path)
        .query_row(
            "SELECT COUNT(*) FROM rcs_media_send_ledger WHERE command_id=?",
            [fixture.command.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn current_owner_can_authorize_group_media() {
    let fixture = MediaTransfer::new();
    assert!(
        fixture
            .a
            .pending_rcs_media_commands(fixture.now)
            .unwrap()
            .iter()
            .any(|c| c.command_id == fixture.command)
    );
    let attachment = fixture
        .a
        .next_rcs_media_attachment(fixture.command, fixture.now)
        .unwrap()
        .unwrap();
    fixture
        .a
        .mark_rcs_media_uploading(fixture.command, attachment.attachment_index)
        .unwrap();
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Go's member digest over the non-self numbers: SHA-256 of the sorted numbers joined by LF.
fn digest(members: &[&str]) -> String {
    let mut sorted = members.to_vec();
    sorted.sort_unstable();
    STANDARD.encode(Sha256::digest(sorted.join("\n").as_bytes()))
}

fn participant(number: &str, is_self: bool) -> Value {
    json!({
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
}

/// Google's complete snapshot: one group with this gateway plus the visible non-self `members`.
fn snapshot(conversations: Vec<Value>) -> String {
    json!({
        "code": "conversation_candidate_snapshot",
        "snapshot_token": "1:2:1",
        "generation": 1,
        "stream_epoch": 2,
        "revision": 1,
        "run_incarnation": "run",
        "pairing_evidence_id": "pairing",
        "complete": true,
        "conversations": conversations,
    })
    .to_string()
}

fn group_at(google_id: &str, members: &[&str], last_message_ms: i64) -> Value {
    let mut participants = vec![participant(SELF, true)];
    participants.extend(members.iter().map(|number| participant(number, false)));
    json!({
        "google_conversation_id": google_id,
        "conversation_type": 2,
        "conversation_status": 1,
        "classification": "eligible",
        "group": true,
        "visible_non_self_count": members.len(),
        "last_message_ms": last_message_ms,
        "participants": participants,
        "name": "Weekend",
        "is_group_chat": true,
        "read_only": false,
        "invisible_participant_count": 0,
        "member_digest": digest(members),
    })
}

/// A fresh target observation of the group: self plus the visible non-self `members`, every
/// timestamp at `at`. The shape is the one the native pending tests use for 1:1 proofs.
fn observation(members: &[&str], at: i64) -> RcsMappingObservation {
    let participants = std::iter::once(RcsParticipantObservation {
        identity: SELF.into(),
        google_participant_id: "p-self".into(),
        identifier_type: 1,
        is_visible: true,
        is_me: true,
    })
    .chain(members.iter().map(|member| RcsParticipantObservation {
        identity: (*member).into(),
        google_participant_id: format!("p-{member}"),
        identifier_type: 1,
        is_visible: true,
        is_me: false,
    }))
    .collect();
    RcsMappingObservation {
        google_conversation_id: GOOGLE.into(),
        google_candidate_count: 1,
        participants,
        conversation_type: RcsConversationType::Rcs,
        status: "eligible".into(),
        send_mode: RcsSendMode::Automatic,
        read_only: false,
        default_outgoing: true,
        selected_sim_id: SUBSCRIPTION.into(),
        selected_sim_own_identity: SELF.into(),
        carrier_binding: NativeCarrierRouteBinding {
            carrier_route_id: SUBSCRIPTION.into(),
            android_subscription_id: 7,
            is_current_default_sms: true,
            own_number_raw: SELF.into(),
            own_number_source: NativeOwnNumberSource::SubscriptionManagerPhoneNumber,
            route_observed_at_ms: at,
            route_context_revision: 1,
            same_handset_evidence_id: "verified-handset".into(),
        },
        outgoing: NativeRcsOutgoing {
            outgoing_id: "google-outgoing".into(),
            sim_participant_id: "google-outgoing".into(),
            own_identity_raw: SELF.into(),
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
            settings_observed_at_ms: at,
            settings_stream_epoch: 1,
            settings_currentness: NativeSettingsCurrentness::ContinuousVerifiedFeed,
            current_settings_sims: vec![NativeRcsOutgoing {
                outgoing_id: "google-outgoing".into(),
                sim_participant_id: "google-outgoing".into(),
                own_identity_raw: SELF.into(),
                sim_payload: NativeRcsSimPayload {
                    two: 2,
                    sim_number: 7,
                },
                rcs_chats_enabled: true,
            }],
            settings_validated_at_ms: at,
            conversation_observed_at_ms: at,
        },
        identity_region: "US".into(),
        observed_at_ms: at,
        context_revision: 1,
        link_generation: 1,
        session_generation: 1,
        canonicalizer_revision: 1,
        mapping_revision: 1,
        link_state: RcsLinkState::Linked,
    }
}

/// A sender and a gateway sharing one vault. The gateway is linked and has a region when `live`.
struct Group {
    _directory: tempfile::TempDir,
    gateway_device: DeviceId,
    gateway_database: PathBuf,
    gateway_config: ClientConfig,
    sender: Client,
    gateway: Client,
    server: Server,
}

impl Group {
    fn new(live: bool) -> Self {
        let directory = tempfile::TempDir::new().unwrap();
        let vault = Vault::new();
        let sender_config = config(&directory, "sender", &vault);
        let gateway_config = config(&directory, "gateway", &vault);
        let sender = unlocked(&sender_config, &vault);
        let gateway = unlocked(&gateway_config, &vault);
        let now = now_ms();
        let book = json!({
            "schema_version": 1,
            "book": {
                "id": "group-region", "owner_device_id": gateway_config.device_id.to_string(),
                "generation": "1", "state": "active", "region": "US"
            },
            "contacts": []
        });
        gateway.capture_contact_book(&book.to_string()).unwrap();
        if live {
            gateway
                .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
                .unwrap();
            gateway
                .verify_rcs_mapping(&observation(&[ALEX, SAM], now), now)
                .unwrap();
        }
        Self {
            _directory: directory,
            gateway_device: gateway_config.device_id,
            gateway_database: gateway_config.database_path.clone(),
            gateway_config,
            sender,
            gateway,
            server: Server::default(),
        }
    }

    /// The desktop sends a group text. The draft carries a carrier route; the gateway decides.
    fn send(&mut self, members: &[&str]) -> (ConversationId, CommandId) {
        self.send_with(members, false, None)
    }

    /// As `send`, carrying the explicit duplicate confirmation a user gives after an unknown create
    /// and the member revision the composer saw (required once the group is Live).
    fn send_with(
        &mut self,
        members: &[&str],
        confirm_duplicate: bool,
        expected_member_revision: Option<u64>,
    ) -> (ConversationId, CommandId) {
        let draft = self
            .sender
            .save_new_compose_draft(ComposeDraftUpdate {
                group_name: None,
                text: "hello group".into(),
                recipients: members.iter().map(|m| (*m).to_owned()).collect(),
                attachment_ids: Vec::new(),
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: self.gateway_device,
                    subscription_id: SUBSCRIPTION.into(),
                }),
            })
            .unwrap();
        let queued = self
            .sender
            .send_compose_draft_for_group(
                draft.draft_id,
                draft.revision,
                GroupDraftSend {
                    group_name: Some("Weekend".into()),
                    expected_member_revision,
                    group_create_confirm_duplicate: confirm_duplicate,
                },
            )
            .unwrap();
        self.server.upload(&self.sender);
        self.server.sync(&self.gateway);
        (draft.conversation_id, queued.command_id)
    }

    fn ingest(&self, snapshot: &str, now: i64) -> GroupIngestReport {
        self.gateway.ingest_group_candidates(snapshot, now).unwrap()
    }

    fn pending(&self, command: CommandId) -> bool {
        self.gateway
            .pending_native_rcs_commands()
            .unwrap()
            .iter()
            .any(|candidate| candidate.command_id == command)
    }

    /// Carrier admission for the command, as the carrier host asks it.
    fn carrier(&self, command: CommandId) -> PermitDecision {
        self.gateway.begin_send_attempt(command).unwrap()
    }
}

fn assert_terminal_refusal(group: &Group, command: CommandId, reason: SendRefusalReason) {
    assert!(
        !group
            .gateway
            .pending_commands()
            .unwrap()
            .iter()
            .any(|c| c.command_id == command)
    );
    assert!(
        !group
            .gateway
            .pending_automatic_commands()
            .unwrap()
            .iter()
            .any(|c| c.command_id == command)
    );
    assert!(
        !group
            .gateway
            .pending_native_rcs_commands()
            .unwrap()
            .iter()
            .any(|c| c.command_id == command)
    );
    let db = gateway_connection(&group.gateway_database);
    let count = || {
        db.query_row("SELECT COUNT(*) FROM outbox", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    let before = count();
    assert_eq!(
        group.gateway.begin_send_attempt(command).unwrap(),
        PermitDecision::Blocked(PermitBlock::GroupRefused(reason))
    );
    assert_eq!(
        group
            .gateway
            .begin_automatic_send_attempt(command, None, now_ms())
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::GroupRefused(reason))
    );
    assert_eq!(count(), before);
}

#[test]
fn reopening_retires_previously_failed_group_refusals_without_emitting_status() {
    let mut group = Group::new(true);
    let (_, refused) = group.send(&[ALEX, SAM]);
    let (_, informational) = group.send(&[ALEX, SAM]);
    let (_, attempted) = group.send(&[ALEX, SAM]);
    let (_, historical) = group.send(&[ALEX, SAM]);
    let (_, media) = group.send(&[ALEX, SAM]);
    let cache = group.gateway.export_native_key_cache(1).unwrap();
    let db = gateway_connection(&group.gateway_database);
    for (command, reason) in [
        (refused, "\"update_required\""),
        (informational, "\"create_not_rcs\""),
        (attempted, "\"update_required\""),
        (historical, "\"update_required\""),
        (media, "\"update_required\""),
    ] {
        db.execute(
            "INSERT OR REPLACE INTO metadata(k,v) VALUES(?,?)",
            rusqlite::params![format!("rcs_group_send_reason_v1/{command}"), reason],
        )
        .unwrap();
        db.execute(
            "UPDATE send_status SET state='failed_before_submission' WHERE command_id=?",
            [command.to_string()],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO attempts(command_id,state) VALUES(?,'failed_before_submission')",
        [attempted.to_string()],
    )
    .unwrap();
    db.execute(
        "UPDATE command_ledger SET historical=1 WHERE command_id=?",
        [historical.to_string()],
    )
    .unwrap();
    db.execute("INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state) VALUES(?,0,?,'pending')", rusqlite::params![media.to_string(), uuid::Uuid::new_v4().to_string()]).unwrap();
    db.execute(
        "DELETE FROM metadata WHERE k='command_ledger_group_refusal_retire_v1'",
        [],
    )
    .unwrap();
    let outbox: i64 = db
        .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
        .unwrap();
    let Group {
        gateway,
        gateway_config,
        _directory,
        ..
    } = group;
    let path = gateway_config.database_path.clone();
    drop(gateway);
    drop(db);
    let reopened =
        Client::open(gateway_config.clone(), DatabaseKey::new(&[7; 32]).unwrap()).unwrap();
    reopened.import_native_key_cache(&cache).unwrap();
    let db = gateway_connection(&path);
    for (command, expected) in [
        (refused, 1),
        (informational, 0),
        (attempted, 0),
        (historical, 0),
        (media, 0),
    ] {
        let retired: i64 = db
            .query_row(
                "SELECT retired FROM command_ledger WHERE command_id=?",
                [command.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(retired, expected);
    }
    assert!(
        !reopened
            .pending_commands()
            .unwrap()
            .iter()
            .any(|c| c.command_id == refused)
    );
    assert!(
        !reopened
            .pending_native_rcs_commands()
            .unwrap()
            .iter()
            .any(|c| c.command_id == refused)
    );
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM outbox", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        outbox
    );
    assert_eq!(
        reopened.begin_send_attempt(refused).unwrap(),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::UpdateRequired))
    );
    assert_eq!(
        reopened
            .begin_automatic_send_attempt(refused, None, now_ms())
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::GroupRefused(
            SendRefusalReason::UpdateRequired
        ))
    );
    drop(db);
    drop(reopened);
    let second = Client::open(gateway_config, DatabaseKey::new(&[7; 32]).unwrap()).unwrap();
    let db = gateway_connection(&path);
    let marker: String = db
        .query_row(
            "SELECT v FROM metadata WHERE k='command_ledger_group_refusal_retire_v1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(marker, "1");
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM outbox", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        outbox
    );
    drop(second);
}

#[test]
fn group_refused_command_stays_refused_after_explicit_unlink() {
    let mut group = Group::new(true);
    let (_, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    assert_eq!(
        group
            .gateway
            .verify_rcs_group_observation(&observation(&[ALEX, SAM, LEE], now), now)
            .unwrap(),
        GroupProofOutcome::MembersChanged
    );
    let db = gateway_connection(&group.gateway_database);
    db.execute(
        "INSERT OR REPLACE INTO metadata(k,v) VALUES(?,?)",
        rusqlite::params![
            format!("rcs_group_send_reason_v1/{command}"),
            "\"members_changed\""
        ],
    )
    .unwrap();
    db.execute(
        "UPDATE send_status SET state='failed_before_submission' WHERE command_id=?",
        [command.to_string()],
    )
    .unwrap();
    let pre_refusal: i64 = db
        .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        group.carrier(command),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::MembersChanged))
    );
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM outbox", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        pre_refusal
    );
    assert_terminal_refusal(&group, command, SendRefusalReason::MembersChanged);
    group
        .gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            now + 1,
            now + 1,
        )
        .unwrap();
    group
        .gateway
        .record_rcs_explicit_unlink_completed(now + 2, now + 2)
        .unwrap();
    let before: i64 = db
        .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
        .unwrap();
    assert_terminal_refusal(&group, command, SendRefusalReason::MembersChanged);
    let attempts: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM attempts WHERE command_id=?",
            [command.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let after: i64 = db
        .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
        .unwrap();
    assert_eq!((attempts, after), (0, before));
}

/// After a native attempt exists, carrier must never permit the same command: it reports the
/// recorded attempt (or a block), so the message cannot also go out as MMS.
fn carrier_never_permits(decision: &PermitDecision) -> bool {
    !matches!(decision, PermitDecision::Permit(_))
}

#[test]
fn live_group_text_routes_to_rcs_once_and_projects_a_group_class() {
    let mut group = Group::new(true);
    let (conversation, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    let report = group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    assert_eq!(report.linked, 1);
    assert_eq!(
        group
            .gateway
            .proved_group_member_revision(conversation)
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        group
            .gateway
            .verify_rcs_group_observation(&observation(&[ALEX, SAM], now), now)
            .unwrap(),
        GroupProofOutcome::Proven
    );

    // D5: the carrier-routed group text is a native candidate and prepares with the member digest.
    assert!(group.pending(command));
    let preparation = group.gateway.prepare_native_rcs_send(command, now).unwrap();
    assert_eq!(
        preparation.expected_member_digest(),
        Some(digest(&[ALEX, SAM]).as_str())
    );
    let committed = group
        .gateway
        .begin_native_rcs_send(preparation, &observation(&[ALEX, SAM], now), now)
        .unwrap();
    assert_eq!(
        committed.expected_member_digest.as_deref(),
        Some(digest(&[ALEX, SAM]).as_str())
    );
    assert_eq!(committed.target.class, NativeRcsTargetClass::Group);

    // Exactly once: the native attempt is recorded, so it is never listed or prepared again, and
    // the carrier path never sends it.
    assert!(!group.pending(command));
    assert!(group.gateway.prepare_native_rcs_send(command, now).is_err());
    assert!(carrier_never_permits(&group.carrier(command)));
}

#[test]
fn member_change_fences_group_send_until_refresh_then_rechecks_roster() {
    use peppy_client_core::{
        GroupMemberChangeAction, GroupMemberChangeAttemptDecision, GroupMemberChangeOutcome,
    };
    let mut group = Group::new(true);
    let (conversation, _) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    let old_revision = group
        .gateway
        .proved_group_member_revision(conversation)
        .unwrap()
        .unwrap();
    let draft = group
        .sender
        .create_compose_draft(Some(conversation))
        .unwrap();
    let draft = group
        .sender
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "old".into(),
                recipients: vec![ALEX.into(), SAM.into()],
                attachment_ids: Vec::new(),
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: group.gateway_device,
                    subscription_id: SUBSCRIPTION.into(),
                }),
            },
        )
        .unwrap();
    let stale = group
        .sender
        .send_compose_draft_for_group(
            draft.draft_id,
            draft.revision,
            GroupDraftSend {
                group_name: Some("Weekend".into()),
                expected_member_revision: Some(old_revision),
                group_create_confirm_duplicate: false,
            },
        )
        .unwrap()
        .command_id;
    group.server.upload(&group.sender);
    group.server.sync(&group.gateway);
    group
        .gateway
        .publish_group_member_change_capability(true)
        .unwrap();
    let request = group
        .gateway
        .request_group_member_change(conversation, GroupMemberChangeAction::Add, LEE)
        .unwrap()
        .request_id
        .unwrap();
    assert!(matches!(
        group
            .gateway
            .begin_group_member_change_attempt(request)
            .unwrap(),
        GroupMemberChangeAttemptDecision::Proceed(_)
    ));
    assert!(matches!(
        group.gateway.prepare_native_rcs_send(stale, now),
        Err(Error::InvalidRequest("group member change settling"))
    ));
    assert!(!group.pending(stale));
    assert!(matches!(
        group.carrier(stale),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    ));
    group
        .gateway
        .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Done, None)
        .unwrap();
    assert!(matches!(
        group.gateway.prepare_native_rcs_send(stale, now),
        Err(Error::InvalidRequest("group member change settling"))
    ));
    let marker = group.gateway.begin_group_member_change_refresh().unwrap();
    let mut changed: Value =
        serde_json::from_str(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM, LEE], now)])).unwrap();
    changed["snapshot_token"] = json!("1:2:2");
    changed["revision"] = json!(2);
    group.ingest(&changed.to_string(), now);
    assert_eq!(
        group
            .gateway
            .release_group_member_change_fences(marker, "1:2:2")
            .unwrap(),
        1
    );
    assert!(matches!(
        group.carrier(stale),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::MembersChanged))
    ));
    assert_terminal_refusal(&group, stale, SendRefusalReason::MembersChanged);
    let revision = group
        .gateway
        .proved_group_member_revision(conversation)
        .unwrap()
        .unwrap();
    group.server.upload(&group.gateway);
    group.server.sync(&group.sender);
    let draft = group
        .sender
        .create_compose_draft(Some(conversation))
        .unwrap();
    let draft = group
        .sender
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "updated".into(),
                recipients: vec![ALEX.into(), SAM.into(), LEE.into()],
                attachment_ids: Vec::new(),
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: group.gateway_device,
                    subscription_id: SUBSCRIPTION.into(),
                }),
            },
        )
        .unwrap();
    let fresh = group
        .sender
        .send_compose_draft_for_group(
            draft.draft_id,
            draft.revision,
            GroupDraftSend {
                group_name: Some("Weekend".into()),
                expected_member_revision: Some(revision),
                group_create_confirm_duplicate: false,
            },
        )
        .unwrap()
        .command_id;
    group.server.upload(&group.sender);
    group.server.sync(&group.gateway);
    let prepared = group.gateway.prepare_native_rcs_send(fresh, now).unwrap();
    let mut current = observation(&[ALEX, SAM, LEE], now);
    current.mapping_revision = revision;
    group
        .gateway
        .begin_native_rcs_send(prepared, &current, now)
        .unwrap();
}

/// Stand-in object store, as `c4_media.rs` has for its own target: the native host uploads
/// ciphertext and reports the server object ID.
#[derive(Default)]
struct Objects(HashMap<String, Vec<u8>>);

impl Objects {
    fn upload_all(&mut self, client: &Client) -> usize {
        let pending = client.pending_uploads().unwrap();
        for object in &pending {
            let bytes = fs::read(client.native_cipher_file(object.attachment_id).unwrap()).unwrap();
            let remote = uuid::Uuid::new_v4().to_string();
            self.0.insert(remote.clone(), bytes);
            client
                .mark_attachment_uploaded(object.attachment_id, &remote)
                .unwrap();
        }
        pending.len()
    }

    fn download_to(&self, object: &CipherObject, path: &Path) {
        fs::write(path, &self.0[object.remote_object_id.as_ref().unwrap()]).unwrap();
    }
}

/// A raw connection to the gateway database, to seed the Google identity a reply targets.
fn gateway_connection(database: &Path) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(database).unwrap();
    connection
        .execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
    connection
}

#[test]
fn group_create_rejects_mismatched_members_even_at_current_revision() {
    let mut group = Group::new(true);
    let (conversation, command) = group.send(&[ALEX, SAM]);
    let db = gateway_connection(&group.gateway_database);
    db.execute(
        "UPDATE conversation_group_members SET canonical_address=? WHERE conversation_id=? AND canonical_address=?",
        rusqlite::params![LEE, conversation.to_string(), SAM],
    )
    .unwrap();
    assert_eq!(
        group
            .gateway
            .begin_rcs_group_create(conversation, command, now_ms())
            .unwrap(),
        GroupCreateBegin::Refused(SendRefusalReason::MembersChanged)
    );
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM rcs_group_create_permits WHERE command_id=?",
            [command.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn unlinked_group_uses_original_receipt_for_late_guard() {
    for automatic in [false, true] {
        for late in [false, true] {
            let mut group = Group::new(true);
            group.send(&[ALEX, SAM]);
            let now = now_ms();
            group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
            let (_, command) = group.send_with(&[ALEX, SAM], false, Some(1));
            let receipt: i64 = gateway_connection(&group.gateway_database)
                .query_row(
                    "SELECT status_at_ms FROM send_status WHERE command_id=? AND producer_device_id=? AND state='persisted_gateway'",
                    rusqlite::params![command.to_string(), group.gateway_device.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
            let durable_receipt: String = gateway_connection(&group.gateway_database)
                .query_row(
                    "SELECT v FROM metadata WHERE k=?",
                    [format!("carrier_gateway_receipt_at_ms_v1/{command}")],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(durable_receipt, receipt.to_string());
            assert!(matches!(
                group.gateway.begin_send_attempt_at(command, now).unwrap(),
                PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
            ));
            gateway_connection(&group.gateway_database)
                .execute(
                    "DELETE FROM send_status WHERE command_id=? AND state='persisted_gateway'",
                    [command.to_string()],
                )
                .unwrap();
            group
                .gateway
                .record_rcs_link_lifecycle(
                    RcsCapabilityState::Unlinked,
                    false,
                    false,
                    false,
                    now + 1,
                    now + 1,
                )
                .unwrap();
            group
                .gateway
                .record_rcs_explicit_unlink_completed(now + 2, now + 2)
                .unwrap();
            let at = receipt + CARRIER_LATE_SEND_LIMIT_MS + if late { 1 } else { -1 };
            if automatic {
                let decision = group
                    .gateway
                    .begin_automatic_send_attempt(command, None, at)
                    .unwrap();
                if late {
                    assert_eq!(
                        decision,
                        AutomaticPermitDecision::AlreadyAttempted(
                            SendState::FailedBeforeSubmission
                        )
                    );
                } else {
                    assert!(matches!(decision, AutomaticPermitDecision::Carrier(_)));
                }
            } else {
                let decision = group.gateway.begin_send_attempt_at(command, at).unwrap();
                if late {
                    assert_eq!(
                        decision,
                        PermitDecision::AlreadyAttempted(SendState::FailedBeforeSubmission)
                    );
                } else {
                    assert!(matches!(decision, PermitDecision::Permit(_)));
                }
            }
        }
    }
}

#[test]
fn mapped_group_carrier_requires_explicit_unlink_completion() {
    let mut group = Group::new(true);
    let (_, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    for (offset, state) in [
        RcsCapabilityState::SignedOut,
        RcsCapabilityState::NeedsRelink,
        RcsCapabilityState::Unlinked,
    ]
    .into_iter()
    .enumerate()
    {
        group
            .gateway
            .record_rcs_link_lifecycle(
                state,
                false,
                false,
                false,
                now + 1 + offset as i64,
                now + 1 + offset as i64,
            )
            .unwrap();
        assert!(carrier_never_permits(&group.carrier(command)));
    }
    group
        .gateway
        .record_rcs_explicit_unlink_completed(now + 4, now + 4)
        .unwrap();
    assert!(matches!(group.carrier(command), PermitDecision::Permit(_)));
    assert!(carrier_never_permits(&group.carrier(command)));
}

#[test]
fn explicit_unlink_does_not_authorize_carrier_for_an_rcs_media_ledger_command() {
    let mut group = Group::new(true);
    let (_, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    let db = gateway_connection(&group.gateway_database);
    db.execute(
        "INSERT INTO rcs_media_send_ledger(command_id,attachment_index,attachment_id,state) VALUES(?,0,'00000000-0000-4000-8000-000000000001','pending')",
        [command.to_string()],
    ).unwrap();
    group
        .gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            now + 1,
            now + 1,
        )
        .unwrap();
    group
        .gateway
        .record_rcs_explicit_unlink_completed(now + 2, now + 2)
        .unwrap();
    assert_eq!(
        group.carrier(command),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
}

#[test]
fn explicit_unlink_still_refuses_a_stale_group_roster() {
    let mut group = Group::new(true);
    let (conversation, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    let db = gateway_connection(&group.gateway_database);
    db.execute(
        "UPDATE conversation_group_members SET canonical_address=? WHERE conversation_id=? AND canonical_address=?",
        rusqlite::params![LEE, conversation.to_string(), SAM],
    ).unwrap();
    group
        .gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            now + 1,
            now + 1,
        )
        .unwrap();
    group
        .gateway
        .record_rcs_explicit_unlink_completed(now + 2, now + 2)
        .unwrap();
    assert_eq!(
        group.carrier(command),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::MembersChanged))
    );
}

/// Fences the group the way a finished membership attempt does, before any full scan ran.
fn fenced_group(group: &mut Group) -> (ConversationId, CommandId) {
    use peppy_client_core::{
        GroupMemberChangeAction, GroupMemberChangeAttemptDecision, GroupMemberChangeOutcome,
    };
    let (conversation, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    group
        .gateway
        .publish_group_member_change_capability(true)
        .unwrap();
    let request = group
        .gateway
        .request_group_member_change(conversation, GroupMemberChangeAction::Add, LEE)
        .unwrap()
        .request_id
        .unwrap();
    assert!(matches!(
        group
            .gateway
            .begin_group_member_change_attempt(request)
            .unwrap(),
        GroupMemberChangeAttemptDecision::Proceed(_)
    ));
    group
        .gateway
        .record_group_member_change_outcome(request, GroupMemberChangeOutcome::Done, None)
        .unwrap();
    (conversation, command)
}

fn fence_count(group: &Group) -> i64 {
    gateway_connection(&group.gateway_database)
        .query_row("SELECT COUNT(*) FROM group_member_change_attempts WHERE commit_seq IS NOT NULL AND fence_released_at_ms IS NULL", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn fenced_group_after_explicit_unlink_is_refused_terminally_not_queued() {
    let mut group = Group::new(true);
    let (_, command) = fenced_group(&mut group);
    let now = now_ms();
    group
        .gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            now + 1,
            now + 1,
        )
        .unwrap();
    group
        .gateway
        .record_rcs_explicit_unlink_completed(now + 2, now + 2)
        .unwrap();
    assert_eq!(
        group.carrier(command),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::MembersChanged))
    );
    assert!(!group.pending(command));
    let recorded: i64 = gateway_connection(&group.gateway_database)
        .query_row(
            "SELECT COUNT(*) FROM metadata WHERE k=? AND v LIKE '%members_changed%'",
            [format!("rcs_group_send_reason_v1/{command}")],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(recorded, 1);
    assert_eq!(fence_count(&group), 1);
}

#[test]
fn fenced_group_while_still_linked_keeps_waiting_for_the_scan() {
    let mut group = Group::new(true);
    let (_, command) = fenced_group(&mut group);
    assert_eq!(
        group.carrier(command),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    );
    assert_eq!(fence_count(&group), 1);
}

#[test]
fn relink_and_full_refresh_release_the_fence_after_an_explicit_unlink() {
    let mut group = Group::new(true);
    let (conversation, command) = fenced_group(&mut group);
    let now = now_ms();
    group
        .gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Unlinked,
            false,
            false,
            false,
            now + 1,
            now + 1,
        )
        .unwrap();
    group
        .gateway
        .record_rcs_explicit_unlink_completed(now + 2, now + 2)
        .unwrap();
    assert_eq!(
        group.carrier(command),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::MembersChanged))
    );
    group
        .gateway
        .record_rcs_link_lifecycle(
            RcsCapabilityState::Linked,
            true,
            true,
            true,
            now + 3,
            now + 3,
        )
        .unwrap();
    let marker = group.gateway.begin_group_member_change_refresh().unwrap();
    let mut changed: Value =
        serde_json::from_str(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM, LEE], now)])).unwrap();
    changed["snapshot_token"] = json!("1:2:2");
    changed["revision"] = json!(2);
    group.ingest(&changed.to_string(), now);
    assert_eq!(
        group
            .gateway
            .release_group_member_change_fences(marker, "1:2:2")
            .unwrap(),
        1
    );
    assert_eq!(fence_count(&group), 0);
    let revision = group
        .gateway
        .proved_group_member_revision(conversation)
        .unwrap()
        .unwrap();
    let draft = group
        .sender
        .create_compose_draft(Some(conversation))
        .unwrap();
    let draft = group
        .sender
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "after relink".into(),
                recipients: vec![ALEX.into(), SAM.into(), LEE.into()],
                attachment_ids: Vec::new(),
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: group.gateway_device,
                    subscription_id: SUBSCRIPTION.into(),
                }),
            },
        )
        .unwrap();
    let fresh = group
        .sender
        .send_compose_draft_for_group(
            draft.draft_id,
            draft.revision,
            GroupDraftSend {
                group_name: Some("Weekend".into()),
                expected_member_revision: Some(revision),
                group_create_confirm_duplicate: false,
            },
        )
        .unwrap()
        .command_id;
    group.server.upload(&group.sender);
    group.server.sync(&group.gateway);
    assert!(group.gateway.prepare_native_rcs_send(fresh, now).is_ok());
}

/// A reply with two images to a group becomes two native media commits. Only the first names the
/// target, so the second image does not become another quoted message.
#[test]
fn group_media_reply_names_the_target_only_on_its_first_image() {
    let mut group = Group::new(true);
    let now = now_ms();
    let mut objects = Objects::default();
    let mut attachment_ids = Vec::new();
    for name in ["first.png", "second.png"] {
        let picture = group._directory.path().join(name);
        let bytes = [b"\x89PNG\r\n\x1a\n".as_slice(), &[name.len() as u8; 256]].concat();
        fs::write(&picture, bytes).unwrap();
        attachment_ids.push(
            group
                .sender
                .prepare_attachment(&picture, "image/png", name)
                .unwrap()
                .attachment_id,
        );
    }
    let draft = group
        .sender
        .save_new_compose_draft(ComposeDraftUpdate {
            group_name: None,
            text: "two of them".into(),
            recipients: vec![ALEX.into(), SAM.into()],
            attachment_ids,
            route: Some(GatewayRoute::Carrier {
                gateway_device_id: group.gateway_device,
                subscription_id: SUBSCRIPTION.into(),
            }),
        })
        .unwrap();
    // The reply target lives in the group's conversation, as a composer reply must.
    let target = group
        .sender
        .capture_incoming(IncomingSms {
            conversation_id: Some(draft.conversation_id),
            sender_address: ALEX.into(),
            body: "look at these".into(),
            provider_message_id: Some("provider-group-media-target".into()),
            imported: true,
        })
        .unwrap();
    let queued = group
        .sender
        .send_compose_draft_with_options(
            draft.draft_id,
            draft.revision,
            ComposeSendOptions {
                group: Some(GroupDraftSend {
                    group_name: Some("Weekend".into()),
                    expected_member_revision: None,
                    group_create_confirm_duplicate: false,
                }),
                reply_to: Some(target.message_id),
                ..ComposeSendOptions::default()
            },
        )
        .unwrap();
    assert_eq!(objects.upload_all(&group.sender), 2);
    group.server.upload(&group.sender);
    group.server.sync(&group.gateway);
    for (position, download) in group
        .gateway
        .pending_downloads()
        .unwrap()
        .iter()
        .enumerate()
    {
        let path = group
            ._directory
            .path()
            .join(format!("download-{position}.bin"));
        objects.download_to(download, &path);
        group
            .gateway
            .install_downloaded_attachment(download.attachment_id, &path)
            .unwrap();
    }
    let report = group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    assert_eq!(report.linked, 1);
    assert_eq!(
        group
            .gateway
            .verify_rcs_group_observation(&observation(&[ALEX, SAM], now), now)
            .unwrap(),
        GroupProofOutcome::Proven
    );
    gateway_connection(&group.gateway_database)
        .execute(
            "INSERT INTO rcs_message_identities(google_message_id,google_conversation_id,conversation_id,ownership_generation,message_id) VALUES(?,?,?,?,?)",
            rusqlite::params![
                "google-target",
                GOOGLE,
                target.conversation_id.to_string(),
                1,
                target.message_id.to_string()
            ],
        )
        .unwrap();

    // The carrier permit hands a group picture to the RCS media work, which materializes its rows.
    assert!(carrier_never_permits(&group.carrier(queued.command_id)));
    for index in 0..2_u32 {
        let command = queued.command_id;
        group
            .gateway
            .mark_rcs_media_uploading(command, index)
            .unwrap();
        // A 32-byte zero key and a 264-byte image: the shape the Go upload hands back.
        let reference = json!({
            "media_id": format!("media-{index}"),
            "key": format!("{}=", "A".repeat(43)),
            "mime": "image/png",
            "size": 264,
            "name": if index == 0 { "first.png" } else { "second.png" },
        })
        .to_string();
        group
            .gateway
            .mark_rcs_media_reference_ready(command, index, &reference, now)
            .unwrap();
        let preparation = group
            .gateway
            .prepare_native_rcs_media_send(command, index, now)
            .unwrap();
        group
            .gateway
            .publish_group_member_change_capability(true)
            .unwrap();
        let request = group
            .gateway
            .request_group_member_change(
                target.conversation_id,
                peppy_client_core::GroupMemberChangeAction::Add,
                LEE,
            )
            .unwrap()
            .request_id
            .unwrap();
        assert!(matches!(
            group
                .gateway
                .begin_group_member_change_attempt(request)
                .unwrap(),
            peppy_client_core::GroupMemberChangeAttemptDecision::Proceed(_)
        ));
        assert!(matches!(
            group
                .gateway
                .prepare_native_rcs_media_send(command, index, now),
            Err(Error::InvalidRequest("group member change settling"))
        ));
        assert!(matches!(
            group
                .gateway
                .begin_native_rcs_send(preparation, &observation(&[ALEX, SAM], now), now),
            Err(Error::InvalidRequest("group member change settling"))
        ));
        group
            .gateway
            .record_group_member_change_outcome(
                request,
                peppy_client_core::GroupMemberChangeOutcome::NotDone,
                None,
            )
            .unwrap();
        let preparation = group
            .gateway
            .prepare_native_rcs_media_send(command, index, now)
            .unwrap();
        let projection = group
            .gateway
            .begin_native_rcs_send(preparation, &observation(&[ALEX, SAM], now), now)
            .unwrap();
        assert_eq!(
            projection.reply_to_google_message_id.as_deref(),
            (index == 0).then_some("google-target"),
            "attachment {index}"
        );
        group
            .gateway
            .record_rcs_media_commit(command, index)
            .unwrap();
        group
            .gateway
            .record_rcs_media_outcome(command, index, "ok")
            .unwrap();
    }
}

#[test]
fn a_stale_composer_revision_is_members_changed_and_never_mms() {
    let mut group = Group::new(true);
    let (conversation, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    assert_eq!(
        group
            .gateway
            .proved_group_member_revision(conversation)
            .unwrap(),
        Some(1)
    );

    // Google adds a member: the group re-proves at revision 2. The command still carries 1.
    let changed = group.ingest(
        &snapshot(vec![group_at(GOOGLE, &[ALEX, SAM, LEE], now)]),
        now,
    );
    assert_eq!(changed.members_changed, 1);
    assert_eq!(
        group
            .gateway
            .proved_group_member_revision(conversation)
            .unwrap(),
        Some(2)
    );
    assert!(matches!(
        group.carrier(command),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::MembersChanged))
    ));
    assert_eq!(
        group.gateway.group_send_reason(command).unwrap(),
        Some(SendRefusalReason::MembersChanged)
    );
    assert!(group.gateway.prepare_native_rcs_send(command, now).is_err());

    // The refusal reaches the sender's other devices through the gateway's send-status event.
    group.server.upload(&group.gateway);
    group.server.sync(&group.sender);
    let sent = group
        .sender
        .messages(conversation)
        .unwrap()
        .into_iter()
        .find(|message| message.payload.direction == peppy_client_core::Direction::Outgoing)
        .unwrap();
    assert_eq!(sent.send_refusal, Some(SendRefusalReason::MembersChanged));
    assert_eq!(
        sent.send_state,
        Some(peppy_client_core::SendState::FailedBeforeSubmission)
    );
}

#[test]
fn a_prepared_group_send_never_falls_back_to_carrier_when_the_roster_changes() {
    let mut group = Group::new(true);
    let (_, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    let preparation = group.gateway.prepare_native_rcs_send(command, now).unwrap();

    // The roster changes between prepare and begin: the native permit is refused and the group
    // pauses. Carrier admission then refuses too, so the message is never sent as MMS.
    group.ingest(
        &snapshot(vec![group_at(GOOGLE, &[ALEX, SAM, LEE], now)]),
        now,
    );
    assert!(matches!(
        group
            .gateway
            .begin_native_rcs_send(preparation, &observation(&[ALEX, SAM], now), now),
        Err(Error::GroupMembersChanged)
    ));
    let decision = group.carrier(command);
    assert!(
        matches!(
            decision,
            PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::MembersChanged))
        ),
        "a prepared group send must not reach carrier, got {decision:?}"
    );
}

#[test]
fn a_withdrawn_group_refuses_its_queued_text() {
    let mut group = Group::new(true);
    let (_, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    // Google's complete snapshot no longer has the group: it is withdrawn.
    group.ingest(&snapshot(Vec::new()), now);
    assert!(matches!(
        group.carrier(command),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::Withdrawn))
    ));
    assert_terminal_refusal(&group, command, SendRefusalReason::Withdrawn);
    assert_eq!(
        group.gateway.group_send_reason(command).unwrap(),
        Some(SendRefusalReason::Withdrawn)
    );
    assert!(group.gateway.prepare_native_rcs_send(command, now).is_err());
}

#[test]
fn an_unlinked_group_text_goes_carrier_mms_as_before() {
    let mut group = Group::new(false);
    let (_, command) = group.send(&[ALEX, SAM]);
    assert!(
        !group.pending(command),
        "an unlinked group is not a native candidate"
    );
    match group.carrier(command) {
        PermitDecision::Permit(received) => {
            assert_eq!(received.message.transport, Transport::Mms);
            assert!(received.message.record.attachments.is_empty());
        }
        other => panic!("an unlinked group text must go carrier MMS, got {other:?}"),
    }
    assert_eq!(group.gateway.group_send_reason(command).unwrap(), None);
}

#[test]
fn a_create_pending_group_text_sends_over_rcs_once_the_created_group_goes_live() {
    let mut group = Group::new(true);
    let (conversation, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();

    // No mapping yet: the message waits for the create. It is neither sent nor refused.
    assert!(matches!(
        group.carrier(command),
        PermitDecision::Blocked(PermitBlock::GroupCreatePending)
    ));
    assert!(!group.pending(command));

    let permit = match group
        .gateway
        .begin_rcs_group_create(conversation, command, now)
        .unwrap()
    {
        GroupCreateBegin::Permit(permit) => permit,
        other => panic!("expected a create permit, got {other:?}"),
    };
    assert_eq!(permit.numbers, vec![ALEX.to_owned(), SAM.to_owned()]);
    assert_eq!(permit.name.as_deref(), Some("Weekend"));
    assert_eq!(
        group
            .gateway
            .commit_rcs_group_create(
                command,
                &json!({"code": "created_rcs_group", "google_conversation_id": GOOGLE}).to_string()
            )
            .unwrap(),
        GroupCreateOutcome::Pending
    );
    assert!(matches!(
        group.carrier(command),
        PermitDecision::Blocked(PermitBlock::GroupCreatePending)
    ));

    // The next complete snapshot proves the created group: the mapping goes Live, and the same
    // queued message is now a native candidate, sent over RCS exactly once.
    let report = group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    assert_eq!(report.linked, 1);
    assert_eq!(
        group
            .gateway
            .proved_group_member_revision(conversation)
            .unwrap(),
        Some(1)
    );
    assert!(group.pending(command));
    assert_eq!(
        group
            .gateway
            .verify_rcs_group_observation(&observation(&[ALEX, SAM], now), now)
            .unwrap(),
        GroupProofOutcome::Proven
    );
    let preparation = group.gateway.prepare_native_rcs_send(command, now).unwrap();
    let committed = group
        .gateway
        .begin_native_rcs_send(preparation, &observation(&[ALEX, SAM], now), now)
        .unwrap();
    assert_eq!(committed.target.class, NativeRcsTargetClass::Group);
    assert!(!group.pending(command));
    assert!(carrier_never_permits(&group.carrier(command)));
}

#[test]
fn pending_group_probes_are_filtered_by_subscription() {
    let mut group = Group::new(true);
    let (first_conversation, first) = group.send(&[ALEX, SAM]);
    let (second_conversation, second) = group.send(&[ALEX, LEE]);
    create_with(&group, first_conversation, first, r#"{"code":"not_rcs"}"#);
    create_with(&group, second_conversation, second, r#"{"code":"not_rcs"}"#);
    let (unproven_conversation, _) = group.send(&[SAM, LEE]);
    let unproven = group
        .sender
        .queue_mms(
            OutgoingMms {
                conversation_id: unproven_conversation,
                recipients: vec![SAM.into(), LEE.into()],
                body: "quick reply".into(),
                attachment_ids: Vec::new(),
                subject: None,
            },
            GatewayRoute::Carrier {
                gateway_device_id: group.gateway_device,
                subscription_id: SUBSCRIPTION.into(),
            },
        )
        .unwrap();
    group.server.upload(&group.sender);
    group.server.sync(&group.gateway);
    gateway_connection(&group.gateway_database).execute(
        "UPDATE command_ledger SET subscription_id='android-subscription-8' WHERE command_id IN (?,?)",
        rusqlite::params![first.to_string(), unproven.command_id.to_string()],
    ).unwrap();
    let pending = group
        .gateway
        .pending_group_carrier_route_at(SUBSCRIPTION, now_ms() + 31_000)
        .unwrap();
    assert_eq!(
        pending
            .probes
            .iter()
            .map(|probe| probe.command_id)
            .collect::<Vec<_>>(),
        vec![second]
    );
    assert_eq!(pending.unproven, 0);
    assert!(
        group
            .gateway
            .pending_group_carrier_route_at("", now_ms())
            .unwrap()
            .probes
            .is_empty()
    );
}

#[test]
fn all_pending_group_probes_are_listed_in_order_without_a_cap() {
    let mut group = Group::new(true);
    let mut commands = Vec::new();
    for index in 0..17 {
        let member = format!("+1415555{:04}", 3000 + index);
        let (conversation, command) = group.send(&[ALEX, &member]);
        create_with(&group, conversation, command, r#"{"code":"not_rcs"}"#);
        commands.push(command);
    }
    let pending = group
        .gateway
        .pending_group_carrier_route_at(SUBSCRIPTION, now_ms() + 31_000)
        .unwrap();
    assert_eq!(
        pending
            .probes
            .iter()
            .map(|probe| probe.command_id)
            .collect::<Vec<_>>(),
        commands
    );
}

#[test]
fn not_rcs_group_with_stale_route_requests_a_route_probe() {
    for automatic in [false, true] {
        let mut group = Group::new(true);
        let (conversation, command) = group.send(&[ALEX, SAM]);
        let now = now_ms();
        group
            .gateway
            .begin_rcs_group_create(conversation, command, now)
            .unwrap();
        group
            .gateway
            .commit_rcs_group_create(command, r#"{"code":"not_rcs"}"#)
            .unwrap();
        let stale = now + 31_000;
        let counts = || {
            let conn = gateway_connection(&group.gateway_database);
            (
                conn.query_row("SELECT COUNT(*) FROM metadata", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
                conn.query_row("SELECT COUNT(*) FROM outbox", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            )
        };
        let before = counts();
        let pending = group
            .gateway
            .pending_group_carrier_route_at(SUBSCRIPTION, stale)
            .unwrap();
        assert_eq!(counts(), before);
        assert_eq!(pending.probes.len(), 1);
        assert_eq!(pending.probes[0].command_id, command);
        assert!(!group.pending(command));
        assert!(matches!(
            group.gateway.begin_send_attempt_at(command, stale).unwrap(),
            PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
        ));
        let before_refusal = counts();
        let context = || {
            gateway_connection(&group.gateway_database)
                .query_row(
                    "SELECT v FROM metadata WHERE k='rcs_mapping_context_v1'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap()
        };
        let previous_context = context();
        let mut wrong_sim = observation(&[ALEX, SAM], stale);
        wrong_sim.selected_sim_id = "android-subscription-8".into();
        wrong_sim.carrier_binding.carrier_route_id = "android-subscription-8".into();
        wrong_sim.carrier_binding.android_subscription_id = 8;
        wrong_sim.outgoing.sim_payload.sim_number = 8;
        wrong_sim.native_evidence.current_settings_sims[0]
            .sim_payload
            .sim_number = 8;
        wrong_sim.context_revision = 2;
        wrong_sim.carrier_binding.route_context_revision = 2;
        wrong_sim.native_evidence.lifetime.context_revision = 2;
        assert!(
            !group
                .gateway
                .verify_group_carrier_route(command, &wrong_sim, stale)
                .unwrap()
        );
        assert_eq!(counts(), before_refusal);
        assert_eq!(context(), previous_context);
        let mut incomplete = observation(&[ALEX, SAM], stale);
        incomplete.native_evidence.current_settings_sims.clear();
        incomplete.context_revision = 2;
        incomplete.carrier_binding.route_context_revision = 2;
        incomplete.native_evidence.lifetime.context_revision = 2;
        assert!(
            !group
                .gateway
                .verify_group_carrier_route(command, &incomplete, stale)
                .unwrap()
        );
        assert_ne!(context(), previous_context);
        assert!(matches!(
            group.gateway.begin_send_attempt_at(command, stale).unwrap(),
            PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
        ));
        let mut fresh = observation(&[ALEX, SAM], stale);
        fresh.context_revision = 2;
        fresh.carrier_binding.route_context_revision = 2;
        fresh.native_evidence.lifetime.context_revision = 2;
        assert!(
            group
                .gateway
                .verify_group_carrier_route(command, &fresh, stale)
                .unwrap()
        );
        if automatic {
            assert!(matches!(
                group
                    .gateway
                    .begin_automatic_send_attempt(command, None, stale)
                    .unwrap(),
                AutomaticPermitDecision::Carrier(_)
            ));
            assert_eq!(
                group
                    .gateway
                    .begin_automatic_send_attempt(command, None, stale)
                    .unwrap(),
                AutomaticPermitDecision::AlreadyAttempted(SendState::AttemptRecorded)
            );
        } else {
            assert!(matches!(
                group.gateway.begin_send_attempt_at(command, stale).unwrap(),
                PermitDecision::Permit(_)
            ));
            assert_eq!(
                group.gateway.begin_send_attempt_at(command, stale).unwrap(),
                PermitDecision::AlreadyAttempted(SendState::AttemptRecorded)
            );
        }
    }
}

#[test]
fn one_route_proof_releases_two_not_rcs_groups_on_the_same_sim() {
    for automatic in [false, true] {
        let mut group = Group::new(true);
        let now = now_ms();
        let (first_conversation, first) = group.send(&[ALEX, SAM]);
        let (second_conversation, second) = group.send(&[ALEX, LEE]);
        for (conversation, command) in [(first_conversation, first), (second_conversation, second)]
        {
            group
                .gateway
                .begin_rcs_group_create(conversation, command, now)
                .unwrap();
            group
                .gateway
                .commit_rcs_group_create(command, r#"{"code":"not_rcs"}"#)
                .unwrap();
        }
        let stale = now + 31_000;
        let probes = group
            .gateway
            .pending_group_carrier_route_at(SUBSCRIPTION, stale)
            .unwrap()
            .probes;
        assert_eq!(
            probes
                .iter()
                .map(|probe| probe.command_id)
                .collect::<Vec<_>>(),
            vec![first, second]
        );
        assert!(
            group
                .gateway
                .verify_group_carrier_route(first, &observation(&[ALEX, SAM], stale), stale)
                .unwrap()
        );
        for command in [first, second] {
            if automatic {
                assert!(matches!(
                    group
                        .gateway
                        .begin_automatic_send_attempt(command, None, stale)
                        .unwrap(),
                    AutomaticPermitDecision::Carrier(_)
                ));
                assert_eq!(
                    group
                        .gateway
                        .begin_automatic_send_attempt(command, None, stale)
                        .unwrap(),
                    AutomaticPermitDecision::AlreadyAttempted(SendState::AttemptRecorded)
                );
            } else {
                assert!(matches!(
                    group.gateway.begin_send_attempt_at(command, stale).unwrap(),
                    PermitDecision::Permit(_)
                ));
                assert_eq!(
                    group.gateway.begin_send_attempt_at(command, stale).unwrap(),
                    PermitDecision::AlreadyAttempted(SendState::AttemptRecorded)
                );
            }
        }
    }
}

#[test]
fn a_verified_group_route_expires_and_is_listed_again() {
    let mut group = Group::new(true);
    let (conversation, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group
        .gateway
        .begin_rcs_group_create(conversation, command, now)
        .unwrap();
    group
        .gateway
        .commit_rcs_group_create(command, r#"{"code":"not_rcs"}"#)
        .unwrap();
    let stale = now + 31_000;
    assert!(
        group
            .gateway
            .verify_group_carrier_route(command, &observation(&[ALEX, SAM], stale), stale)
            .unwrap()
    );
    let expired = stale + 31_000;
    assert_eq!(
        group
            .gateway
            .pending_group_carrier_route_at(SUBSCRIPTION, expired)
            .unwrap()
            .probes[0]
            .command_id,
        command
    );
    assert!(matches!(
        group
            .gateway
            .begin_automatic_send_attempt(command, None, expired)
            .unwrap(),
        AutomaticPermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    ));
}

#[test]
fn a_group_without_a_create_answer_is_counted_as_unproven() {
    let mut group = Group::new(true);
    let (conversation, _) = group.send(&[ALEX, SAM]);
    let queued = group
        .sender
        .queue_mms(
            OutgoingMms {
                conversation_id: conversation,
                recipients: vec![ALEX.into(), SAM.into()],
                body: "quick reply".into(),
                attachment_ids: Vec::new(),
                subject: None,
            },
            GatewayRoute::Carrier {
                gateway_device_id: group.gateway_device,
                subscription_id: SUBSCRIPTION.into(),
            },
        )
        .unwrap();
    group.server.upload(&group.sender);
    group.server.sync(&group.gateway);
    let pending = group
        .gateway
        .pending_group_carrier_route_at(SUBSCRIPTION, now_ms() + 31_000)
        .unwrap();
    assert!(pending.probes.is_empty());
    assert_eq!(pending.unproven, 1);
    assert!(!group.pending(queued.command_id));
}

#[test]
fn group_attachment_route_probe_does_not_materialize_rcs_media() {
    let mut group = Group::new(true);
    let now = now_ms();
    let picture = group._directory.path().join("route.png");
    fs::write(
        &picture,
        [b"\x89PNG\r\n\x1a\n".as_slice(), &[1; 256]].concat(),
    )
    .unwrap();
    let attachment = group
        .sender
        .prepare_attachment(&picture, "image/png", "route.png")
        .unwrap()
        .attachment_id;
    let draft = group
        .sender
        .save_new_compose_draft(ComposeDraftUpdate {
            group_name: None,
            text: "picture".into(),
            recipients: vec![ALEX.into(), SAM.into()],
            attachment_ids: vec![attachment],
            route: Some(GatewayRoute::Carrier {
                gateway_device_id: group.gateway_device,
                subscription_id: SUBSCRIPTION.into(),
            }),
        })
        .unwrap();
    let queued = group
        .sender
        .send_compose_draft_for_group(
            draft.draft_id,
            draft.revision,
            GroupDraftSend {
                group_name: Some("Weekend".into()),
                expected_member_revision: None,
                group_create_confirm_duplicate: false,
            },
        )
        .unwrap();
    let mut objects = Objects::default();
    assert_eq!(objects.upload_all(&group.sender), 1);
    group.server.upload(&group.sender);
    group.server.sync(&group.gateway);
    for download in group.gateway.pending_downloads().unwrap() {
        let path = group._directory.path().join("route-download.bin");
        objects.download_to(&download, &path);
        group
            .gateway
            .install_downloaded_attachment(download.attachment_id, &path)
            .unwrap();
    }
    create_with(
        &group,
        draft.conversation_id,
        queued.command_id,
        r#"{"code":"not_rcs"}"#,
    );
    let stale = now + 31_000;
    let count = || {
        gateway_connection(&group.gateway_database)
            .query_row("SELECT COUNT(*) FROM rcs_media_send_ledger", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(count(), 0);
    assert_eq!(
        group
            .gateway
            .pending_group_carrier_route_at(SUBSCRIPTION, stale)
            .unwrap()
            .probes[0]
            .command_id,
        queued.command_id
    );
    assert_eq!(count(), 0);
    assert!(
        group
            .gateway
            .verify_group_carrier_route(queued.command_id, &observation(&[ALEX, SAM], stale), stale)
            .unwrap()
    );
    assert_eq!(count(), 0);
}

#[test]
fn unresolved_and_refused_create_states_never_offer_carrier_route_probes() {
    for state in ["pending", "unknown", "refused"] {
        let mut group = Group::new(true);
        let (conversation, command) = group.send(&[ALEX, SAM]);
        let answer = if state == "unknown" {
            r#"{"code":"unknown"}"#
        } else {
            r#"{"code":"created_rcs_group","google_conversation_id":"g-weekend"}"#
        };
        create_with(&group, conversation, command, answer);
        if state == "refused" {
            group.ingest(
                &snapshot(vec![group_at(GOOGLE, &[ALEX, LEE], now_ms())]),
                now_ms(),
            );
        }
        assert!(matches!(
            (
                state,
                group.gateway.group_create_state(conversation).unwrap()
            ),
            ("pending", GroupCreateState::Pending)
                | ("unknown", GroupCreateState::Unknown)
                | ("refused", GroupCreateState::Refused(_))
        ));
        group
            .sender
            .queue_mms(
                OutgoingMms {
                    conversation_id: conversation,
                    recipients: vec![ALEX.into(), SAM.into()],
                    body: "quick reply".into(),
                    attachment_ids: Vec::new(),
                    subject: None,
                },
                GatewayRoute::Carrier {
                    gateway_device_id: group.gateway_device,
                    subscription_id: SUBSCRIPTION.into(),
                },
            )
            .unwrap();
        group.server.upload(&group.sender);
        group.server.sync(&group.gateway);
        let pending = group
            .gateway
            .pending_group_carrier_route_at(SUBSCRIPTION, now_ms() + 31_000)
            .unwrap();
        assert!(pending.probes.is_empty(), "{state}");
        assert_eq!(pending.unproven, 0, "{state}");
    }
}

#[test]
fn a_create_that_is_not_rcs_informs_that_message_and_later_sends_are_not_informed() {
    let mut group = Group::new(true);
    let (conversation, first) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group
        .gateway
        .begin_rcs_group_create(conversation, first, now)
        .unwrap();
    assert_eq!(
        group
            .gateway
            .commit_rcs_group_create(first, r#"{"code":"not_rcs"}"#)
            .unwrap(),
        GroupCreateOutcome::NotRcs
    );
    assert_eq!(
        group.gateway.group_send_reason(first).unwrap(),
        Some(SendRefusalReason::CreateNotRcs)
    );
    assert!(
        !group.pending(first),
        "a not-RCS group never takes the RCS path"
    );

    // A later message to the same group is not a create trigger and carries no reason.
    let (_, later) = group.send(&[ALEX, SAM]);
    assert_eq!(group.gateway.group_send_reason(later).unwrap(), None);
    assert!(!group.pending(later));
    assert!(!matches!(
        group.carrier(later),
        PermitDecision::Blocked(PermitBlock::GroupCreatePending)
    ));
}

#[test]
fn an_unknown_create_refuses_the_message_as_create_unconfirmed_and_never_creates_again() {
    let mut group = Group::new(true);
    let (conversation, first) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group
        .gateway
        .begin_rcs_group_create(conversation, first, now)
        .unwrap();
    assert_eq!(
        group
            .gateway
            .commit_rcs_group_create(first, r#"{"code":"unknown"}"#)
            .unwrap(),
        GroupCreateOutcome::Unknown
    );
    assert!(matches!(
        group.carrier(first),
        PermitDecision::Blocked(PermitBlock::GroupRefused(
            SendRefusalReason::CreateUnconfirmed
        ))
    ));
    assert_terminal_refusal(&group, first, SendRefusalReason::CreateUnconfirmed);
    assert_eq!(
        group.gateway.group_send_reason(first).unwrap(),
        Some(SendRefusalReason::CreateUnconfirmed)
    );

    // The next message does not create a second group while the outcome is unknown.
    let (_, second) = group.send(&[ALEX, SAM]);
    assert!(matches!(
        group.carrier(second),
        PermitDecision::Blocked(PermitBlock::GroupRefused(
            SendRefusalReason::CreateUnconfirmed
        ))
    ));
    assert!(
        group
            .gateway
            .begin_rcs_group_create(conversation, second, now)
            .is_ok_and(|begin| matches!(
                begin,
                GroupCreateBegin::Refused(SendRefusalReason::CreateUnconfirmed)
            ))
    );
}

/// Begins the message's create permit and commits Google's `answer` for it.
fn create_with(
    group: &Group,
    conversation: ConversationId,
    command: CommandId,
    answer: &str,
) -> GroupCreateOutcome {
    match group
        .gateway
        .begin_rcs_group_create(conversation, command, now_ms())
        .unwrap()
    {
        GroupCreateBegin::Permit(_) => {}
        other => panic!("expected a create permit, got {other:?}"),
    }
    group
        .gateway
        .commit_rcs_group_create(command, answer)
        .unwrap()
}

/// A message whose own create went unknown is terminal: no candidate, no native prepare, and carrier
/// refuses it as create-unconfirmed, whatever the group later links to.
fn assert_terminal(group: &Group, command: CommandId) {
    assert!(!group.pending(command));
    assert!(
        group
            .gateway
            .prepare_native_rcs_send(command, now_ms())
            .is_err()
    );
    assert!(matches!(
        group.carrier(command),
        PermitDecision::Blocked(PermitBlock::GroupRefused(
            SendRefusalReason::CreateUnconfirmed
        ))
    ));
}

#[test]
fn an_unknown_create_message_stays_unsent_when_a_confirmed_duplicate_links_the_group() {
    let mut group = Group::new(true);
    let (conversation, first) = group.send(&[ALEX, SAM]);
    assert_eq!(
        create_with(&group, conversation, first, r#"{"code":"unknown"}"#),
        GroupCreateOutcome::Unknown
    );
    // The user chooses to create again: a new command carrying the same text.
    let (_, second) = group.send_with(&[ALEX, SAM], true, Some(1));
    let created =
        json!({"code": "created_rcs_group", "google_conversation_id": GOOGLE}).to_string();
    assert_eq!(
        create_with(&group, conversation, second, &created),
        GroupCreateOutcome::Pending
    );
    let now = now_ms();
    let report = group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    assert_eq!(report.linked, 1);

    assert!(group.pending(second));
    assert_terminal(&group, first);
    let preparation = group.gateway.prepare_native_rcs_send(second, now).unwrap();
    group
        .gateway
        .begin_native_rcs_send(preparation, &observation(&[ALEX, SAM], now), now)
        .unwrap();
    assert!(!group.pending(second));
    assert_terminal(&group, first);
}

#[test]
fn an_unknown_create_message_never_reenters_carrier_when_the_duplicate_is_not_rcs() {
    let mut group = Group::new(true);
    let (conversation, first) = group.send(&[ALEX, SAM]);
    assert_eq!(
        create_with(&group, conversation, first, r#"{"code":"unknown"}"#),
        GroupCreateOutcome::Unknown
    );
    let (_, second) = group.send_with(&[ALEX, SAM], true, Some(1));
    assert_eq!(
        create_with(&group, conversation, second, r#"{"code":"not_rcs"}"#),
        GroupCreateOutcome::NotRcs
    );
    assert!(!group.pending(second), "a not-RCS group takes no RCS path");
    assert_terminal(&group, first);
}

#[test]
fn an_unknown_create_message_stays_unsent_after_a_later_positive_reconciliation() {
    let mut group = Group::new(true);
    let (conversation, first) = group.send(&[ALEX, SAM]);
    assert_eq!(
        create_with(&group, conversation, first, r#"{"code":"unknown"}"#),
        GroupCreateOutcome::Unknown
    );
    let now = now_ms();
    let mut uncertain: Value = serde_json::from_str(&snapshot(vec![group_at(
        GOOGLE,
        &[ALEX, SAM],
        now + 60_000,
    )]))
    .unwrap();
    uncertain["unidentified_conversations"] = json!([group_at("", &[ALEX, SAM], 0)]);
    let deferred = group.ingest(&uncertain.to_string(), now);
    assert_eq!(deferred.linked, 0);
    assert_eq!(
        group.gateway.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
    let mut archived = group_at("", &[ALEX, SAM], 0);
    archived["conversation_status"] = json!(2);
    uncertain["unidentified_conversations"] = json!([archived]);
    let report = group.ingest(&uncertain.to_string(), now);
    assert_eq!(report.linked, 1);
    assert_eq!(
        group.gateway.group_create_state(conversation).unwrap(),
        GroupCreateState::Linked
    );
    assert_terminal(&group, first);
}

/// Uploads the gateway's pending synced events and delivers them to the desktop-side device.
fn deliver_to_desktop(group: &mut Group) {
    group.server.upload(&group.gateway);
    group.server.sync(&group.sender);
}

#[test]
fn a_remote_device_shows_the_gateways_link_state_from_synced_authority() {
    let mut group = Group::new(true);
    let (conversation, _command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    deliver_to_desktop(&mut group);
    let view = group.sender.group_view(conversation).unwrap().unwrap();
    assert_eq!(view.state, GroupLinkState::Live);
    assert!(!view.can_create);
    assert!(!view.create_needs_confirmation);

    // A non-gateway device that runs its own reconciliation must not overwrite the gateway's state.
    group
        .sender
        .ingest_group_candidates(&snapshot(vec![]), now)
        .unwrap();
    let after_local_sync = group.sender.group_view(conversation).unwrap().unwrap();
    assert_eq!(after_local_sync.state, GroupLinkState::Live);

    // One visible non-self member is no longer provable: the gateway pauses the group.
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX], now)]), now);
    deliver_to_desktop(&mut group);
    let paused = group.sender.group_view(conversation).unwrap().unwrap();
    assert_eq!(paused.state, GroupLinkState::Paused);

    // The group vanishes from a complete snapshot: withdrawn, and never shown as unlinked.
    group.ingest(&snapshot(vec![]), now);
    deliver_to_desktop(&mut group);
    let withdrawn = group.sender.group_view(conversation).unwrap().unwrap();
    assert_eq!(withdrawn.state, GroupLinkState::Withdrawn);
}

#[test]
fn a_remote_device_shows_an_unknown_create_as_needing_confirmation() {
    let mut group = Group::new(true);
    let (conversation, first) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group
        .gateway
        .begin_rcs_group_create(conversation, first, now)
        .unwrap();
    group
        .gateway
        .commit_rcs_group_create(first, r#"{"code":"unknown"}"#)
        .unwrap();
    deliver_to_desktop(&mut group);
    let view = group.sender.group_view(conversation).unwrap().unwrap();
    assert!(view.create_needs_confirmation);
    assert!(!view.can_create);
    assert_eq!(view.state, GroupLinkState::Unlinked);
}

fn group_eligibility(group: &Group, conversation: ConversationId) -> Option<RcsEligibility> {
    group
        .gateway
        .rcs_eligibility_projection(conversation, group.gateway_device, now_ms())
        .unwrap()
        .map(|projection| projection.eligibility)
}

#[test]
fn group_eligibility_follows_the_live_lifecycle_without_injected_projections() {
    let mut group = Group::new(true);
    let now = now_ms();
    group
        .gateway
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: group.gateway_device,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 10,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &[],
            now,
        )
        .unwrap();
    let (conversation, _command) = group.send(&[ALEX, SAM]);

    // Ingest publishes eligibility itself once the group is Live.
    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    assert_eq!(
        group_eligibility(&group, conversation),
        Some(RcsEligibility::Eligible)
    );

    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX], now)]), now);
    assert_eq!(
        group_eligibility(&group, conversation),
        Some(RcsEligibility::NotEligible)
    );

    group.ingest(&snapshot(vec![group_at(GOOGLE, &[ALEX, SAM], now)]), now);
    assert_eq!(
        group_eligibility(&group, conversation),
        Some(RcsEligibility::Eligible)
    );

    group.ingest(&snapshot(vec![]), now);
    assert_eq!(
        group_eligibility(&group, conversation),
        Some(RcsEligibility::NotEligible)
    );
}

/// A not-RCS group whose route the gateway lists as a carrier probe at the stale time.
fn not_rcs_probe() -> (Group, CommandId, i64) {
    let mut group = Group::new(true);
    let (conversation, command) = group.send(&[ALEX, SAM]);
    let now = now_ms();
    group
        .gateway
        .begin_rcs_group_create(conversation, command, now)
        .unwrap();
    group
        .gateway
        .commit_rcs_group_create(command, r#"{"code":"not_rcs"}"#)
        .unwrap();
    let stale = now + 31_000;
    let probes = group
        .gateway
        .pending_group_carrier_route_at(SUBSCRIPTION, stale)
        .unwrap();
    assert_eq!(probes.probes.len(), 1);
    assert_eq!(probes.probes[0].command_id, command);
    (group, command, stale)
}

/// A fresh observation of the probe's chat on the probe's SIM, at the next route context revision.
fn fresh_observation(at: i64) -> RcsMappingObservation {
    let mut fresh = observation(&[ALEX, SAM], at);
    fresh.context_revision = 2;
    fresh.carrier_binding.route_context_revision = 2;
    fresh.native_evidence.lifetime.context_revision = 2;
    fresh
}

fn stored_route_context(group: &Group) -> String {
    gateway_connection(&group.gateway_database)
        .query_row(
            "SELECT v FROM metadata WHERE k='rcs_mapping_context_v1'",
            [],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
}

/// The gateway's own phone rule set refuses sends to `member`, as the desktop would have written it.
fn refuse_member_on_gateway(group: &Group, member: &str) {
    let now = now_ms();
    group.gateway.publish_phone_rules_capability(now).unwrap();
    let rules: peppy_phone_rules::RuleSet = serde_json::from_value(json!({"rules": [{
        "id": "refuse-member",
        "trigger": "sendDispatch",
        "conditions": [{"type": "address", "anyOf": [member]}],
        "actions": ["refuseSend"]
    }]}))
    .unwrap();
    group
        .gateway
        .set_phone_rule_set(
            group.gateway_device,
            "dev.peppy.rules",
            "Rules",
            &rules,
            now,
        )
        .unwrap();
}

#[test]
fn a_proven_not_rcs_route_verifies_with_a_fresh_observation_and_no_rule() {
    let (group, command, stale) = not_rcs_probe();

    assert!(
        group
            .gateway
            .verify_group_carrier_route(command, &fresh_observation(stale), stale)
            .unwrap()
    );
}

#[test]
fn a_held_proven_route_reports_the_hold_and_persists_no_route_context() {
    let (group, command, stale) = not_rcs_probe();
    refuse_member_on_gateway(&group, ALEX);
    let before = stored_route_context(&group);

    assert!(matches!(
        group
            .gateway
            .verify_group_carrier_route(command, &fresh_observation(stale), stale),
        Err(Error::InvalidRequest("held by phone rule"))
    ));
    assert_eq!(stored_route_context(&group), before);
}

#[test]
fn a_held_route_on_the_wrong_sim_is_not_current_and_not_held() {
    let (group, command, stale) = not_rcs_probe();
    refuse_member_on_gateway(&group, ALEX);
    let before = stored_route_context(&group);
    let mut wrong_sim = fresh_observation(stale);
    wrong_sim.selected_sim_id = "android-subscription-8".into();
    wrong_sim.carrier_binding.carrier_route_id = "android-subscription-8".into();
    wrong_sim.carrier_binding.android_subscription_id = 8;

    assert!(
        !group
            .gateway
            .verify_group_carrier_route(command, &wrong_sim, stale)
            .unwrap()
    );
    assert_eq!(stored_route_context(&group), before);
}

#[test]
fn a_held_route_with_an_incomplete_observation_is_not_current_and_not_held() {
    let (group, command, stale) = not_rcs_probe();
    refuse_member_on_gateway(&group, ALEX);
    let mut incomplete = fresh_observation(stale);
    incomplete.native_evidence.current_settings_sims.clear();

    assert!(
        !group
            .gateway
            .verify_group_carrier_route(command, &incomplete, stale)
            .unwrap()
    );
}

#[test]
fn a_retired_probe_with_a_matching_rule_is_not_current_and_not_held() {
    let (group, command, stale) = not_rcs_probe();
    refuse_member_on_gateway(&group, ALEX);
    group
        .gateway
        .retire_unattempted_commands_from_producers(&[group.sender.device_id().unwrap()])
        .unwrap();

    assert!(
        !group
            .gateway
            .verify_group_carrier_route(command, &fresh_observation(stale), stale)
            .unwrap()
    );
}
