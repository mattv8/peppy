//! Create-on-first-send, unknown-outcome blocking, and create reconciliation (M4 C4c).
#[path = "common/mod.rs"]
mod common;

use common::*;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const GOOGLE: &str = "g-weekend";
const OTHER_GOOGLE: &str = "g-weekend-two";
// Valid numbers: provider-row routing canonicalises with libphonenumber, which rejects `555`.
const SELF: &str = "+14155550100";
const ALEX: &str = "+14155552671";
const SAM: &str = "+14155552672";
const LEE: &str = "+14155552673";

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn sqlcipher(path: &Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
    connection
}

fn publish_current_gateway(client: &Client, config: &ClientConfig) {
    let now = now_ms();
    client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: config.device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &[],
            now,
        )
        .unwrap();
}

/// The link is Live for this gateway: a linked lifecycle and a mapping context.
fn link_live(client: &Client, config: &ClientConfig) {
    let now = now_ms();
    client
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
        .unwrap();
    sqlcipher(&config.database_path)
        .execute(
            "INSERT INTO metadata(k,v) VALUES('rcs_mapping_context_v1',?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            [json!({
                "link_generation": 1,
                "session_generation": 1,
                "context_revision": 1,
                "link_state": 0,
            })
            .to_string()],
        )
        .unwrap();
}

fn observation(at: i64) -> RcsMappingObservation {
    let outgoing = NativeRcsOutgoing {
        outgoing_id: "google-outgoing".into(),
        sim_participant_id: "google-outgoing".into(),
        own_identity_raw: SELF.into(),
        sim_payload: NativeRcsSimPayload {
            two: 2,
            sim_number: 7,
        },
        rcs_chats_enabled: true,
    };
    RcsMappingObservation {
        google_conversation_id: GOOGLE.into(),
        google_candidate_count: 1,
        participants: [(SELF, true), (ALEX, false), (SAM, false)]
            .into_iter()
            .map(|(identity, is_me)| RcsParticipantObservation {
                identity: identity.into(),
                google_participant_id: if is_me {
                    "p-self".into()
                } else {
                    format!("p-{identity}")
                },
                identifier_type: 1,
                is_visible: true,
                is_me,
            })
            .collect(),
        conversation_type: RcsConversationType::Rcs,
        status: "eligible".into(),
        send_mode: RcsSendMode::Automatic,
        read_only: false,
        default_outgoing: true,
        selected_sim_id: "android-subscription-7".into(),
        selected_sim_own_identity: SELF.into(),
        carrier_binding: NativeCarrierRouteBinding {
            carrier_route_id: "android-subscription-7".into(),
            android_subscription_id: 7,
            is_current_default_sms: true,
            own_number_raw: SELF.into(),
            own_number_source: NativeOwnNumberSource::SubscriptionManagerPhoneNumber,
            route_observed_at_ms: at,
            route_context_revision: 1,
            same_handset_evidence_id: "verified-handset".into(),
        },
        outgoing: outgoing.clone(),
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
            current_settings_sims: vec![outgoing],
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

struct Fixture {
    _directory: tempfile::TempDir,
    client: Client,
    sender: Client,
    config: ClientConfig,
    vault: Vault,
    server: RefCell<Server>,
}

fn fixture(live: bool) -> Fixture {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let config = config(&directory, "rcs-group-create", &vault);
    let client = unlocked(&config, &vault);
    let sender = unlocked(&common::config(&directory, "sender", &vault), &vault);
    if live {
        publish_current_gateway(&client, &config);
        link_live(&client, &config);
    }
    Fixture {
        _directory: directory,
        client,
        sender,
        config,
        vault,
        server: RefCell::new(Server::default()),
    }
}

fn accept_carrier_route(fixture: &Fixture) {
    let now = now_ms();
    let mut route = observation(now);
    route.google_candidate_count = 0;
    route.native_evidence.google_candidate_count = 0;
    fixture.client.verify_rcs_mapping(&route, now).unwrap();
}

#[test]
fn fresh_carrier_route_permits_unlinked_group_mms() {
    let fixture = fixture(true);
    accept_carrier_route(&fixture);
    let draft = fixture
        .sender
        .save_new_compose_draft(ComposeDraftUpdate {
            group_name: None,
            text: "ordinary group".into(),
            recipients: vec![ALEX.into(), SAM.into()],
            attachment_ids: Vec::new(),
            route: Some(GatewayRoute::Carrier {
                gateway_device_id: fixture.config.device_id,
                subscription_id: "android-subscription-7".into(),
            }),
        })
        .unwrap();
    let command = fixture
        .sender
        .send_compose_draft(draft.draft_id, draft.revision)
        .unwrap()
        .command_id;
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&fixture.sender);
        server.sync(&fixture.client);
    }
    let decision = fixture.client.begin_send_attempt(command).unwrap();
    assert!(
        matches!(decision, PermitDecision::Permit(_)),
        "{decision:?}"
    );
}

/// Sends a draft to `recipients` as a group send and returns the conversation and command.
/// Recording the create request is the gateway's receive step; the tests write it directly.
fn group_send(
    fixture: &Fixture,
    recipients: &[&str],
    confirm_duplicate: bool,
) -> (ConversationId, CommandId) {
    let draft = fixture
        .sender
        .save_new_compose_draft(ComposeDraftUpdate {
            group_name: None,
            text: "hello".into(),
            recipients: recipients.iter().map(|r| (*r).to_owned()).collect(),
            attachment_ids: Vec::new(),
            route: Some(GatewayRoute::Carrier {
                gateway_device_id: fixture.config.device_id,
                subscription_id: "sub-1".into(),
            }),
        })
        .unwrap();
    let queued = fixture
        .sender
        .send_compose_draft_for_group(
            draft.draft_id,
            draft.revision,
            GroupDraftSend {
                group_name: Some("Weekend".into()),
                expected_member_revision: None,
                group_create_confirm_duplicate: confirm_duplicate,
            },
        )
        .unwrap();
    let mut server = fixture.server.borrow_mut();
    server.upload(&fixture.sender);
    server.sync(&fixture.client);
    record_create_request(fixture, queued.command_id, confirm_duplicate);
    (draft.conversation_id, queued.command_id)
}

#[test]
fn retired_group_command_cannot_issue_a_create_permit() {
    let fixture = fixture(true);
    let (conversation, command) = group_send(&fixture, &[ALEX, SAM], false);
    let db = sqlcipher(&fixture.config.database_path);
    db.execute(
        "UPDATE command_ledger SET retired=1 WHERE command_id=?",
        [command.to_string()],
    )
    .unwrap();
    assert!(matches!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms()),
        Err(Error::NotFound)
    ));
    assert_no_create_permit(&db, command);
}

#[test]
fn replayed_link_on_another_gateway_blocks_old_create_request() {
    let fixture = fixture(true);
    let (conversation, command) = group_send(&fixture, &[ALEX, SAM], false);
    let owner_config = config(&fixture._directory, "other-gateway", &fixture.vault);
    let owner = unlocked(&owner_config, &fixture.vault);
    publish_current_gateway(&owner, &owner_config);
    link_live(&owner, &owner_config);
    {
        let server = fixture.server.borrow_mut();
        server.sync(&owner);
    }
    let report = owner
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
            now_ms(),
        )
        .unwrap();
    assert_eq!(report.linked, 1);
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&owner);
        server.sync(&fixture.client);
    }
    assert_eq!(
        fixture
            .client
            .group_view(conversation)
            .unwrap()
            .unwrap()
            .state,
        GroupLinkState::Live
    );
    assert!(matches!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms()),
        Err(Error::InvalidRequest("group create not permitted"))
    ));
    assert_no_create_permit(&sqlcipher(&fixture.config.database_path), command);
    assert!(matches!(
        fixture.client.begin_send_attempt(command).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    ));
}

#[test]
fn replayed_withdrawal_refuses_old_create_and_carrier_send() {
    let fixture = fixture(true);
    let (conversation, command) = group_send(&fixture, &[ALEX, SAM], false);
    let owner_config = config(&fixture._directory, "withdrawn-owner", &fixture.vault);
    let owner = unlocked(&owner_config, &fixture.vault);
    publish_current_gateway(&owner, &owner_config);
    link_live(&owner, &owner_config);
    fixture.server.borrow_mut().sync(&owner);
    let report = owner
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
            now_ms(),
        )
        .unwrap();
    assert_eq!(report.linked, 1);
    owner
        .ingest_group_candidates(&snapshot(2, Vec::new()), now_ms())
        .unwrap();
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&owner);
        server.sync(&fixture.client);
    }
    assert_eq!(
        fixture
            .client
            .group_view(conversation)
            .unwrap()
            .unwrap()
            .state,
        GroupLinkState::Withdrawn
    );
    assert!(matches!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms()),
        Err(Error::InvalidRequest("group create not permitted"))
    ));
    assert_no_create_permit(&sqlcipher(&fixture.config.database_path), command);
    assert!(matches!(
        fixture.client.begin_send_attempt(command).unwrap(),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::Withdrawn))
    ));
    assert_eq!(
        fixture.client.group_send_reason(command).unwrap(),
        Some(SendRefusalReason::Withdrawn)
    );
}

fn reviewed_send(fixture: &Fixture, conversation: ConversationId) -> CommandId {
    let revision = fixture
        .sender
        .group_view(conversation)
        .unwrap()
        .unwrap()
        .member_revision;
    reviewed_send_with_revision(fixture, conversation, revision)
}

fn reviewed_send_with_revision(
    fixture: &Fixture,
    conversation: ConversationId,
    revision: u64,
) -> CommandId {
    let update = ComposeDraftUpdate {
        group_name: None,
        text: "reviewed".into(),
        recipients: vec![ALEX.into(), SAM.into()],
        attachment_ids: Vec::new(),
        route: Some(GatewayRoute::Carrier {
            gateway_device_id: fixture.config.device_id,
            subscription_id: "android-subscription-7".into(),
        }),
    };
    let sender_db = sqlcipher(&fixture._directory.path().join("sender.db"));
    let existing: Option<String> = sender_db
        .query_row(
            "SELECT draft_id FROM compose_drafts WHERE conversation_id=?",
            [conversation.to_string()],
            |row| row.get(0),
        )
        .optional()
        .unwrap();
    let draft = if let Some(id) = existing {
        let draft = fixture
            .sender
            .compose_draft(id.parse().unwrap())
            .unwrap()
            .unwrap();
        fixture
            .sender
            .save_compose_draft(draft.draft_id, draft.revision, update)
            .unwrap()
    } else {
        let draft = fixture.sender.save_new_compose_draft(update).unwrap();
        sender_db
            .execute(
                "UPDATE compose_drafts SET conversation_id=? WHERE draft_id=?",
                [conversation.to_string(), draft.draft_id.to_string()],
            )
            .unwrap();
        draft
    };
    let command = fixture
        .sender
        .send_compose_draft_for_group(
            draft.draft_id,
            draft.revision,
            GroupDraftSend {
                group_name: None,
                expected_member_revision: Some(revision),
                group_create_confirm_duplicate: false,
            },
        )
        .unwrap()
        .command_id;
    let mut server = fixture.server.borrow_mut();
    server.upload(&fixture.sender);
    server.sync(&fixture.client);
    command
}

#[test]
fn restored_withdrawn_owner_without_mapping_refuses_carrier() {
    let fixture = fixture(true);
    accept_carrier_route(&fixture);
    fixture
        .client
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
            now_ms(),
        )
        .unwrap();
    let db = sqlcipher(&fixture.config.database_path);
    let conversation: ConversationId = db
        .query_row(
            "SELECT conversation_id FROM rcs_group_mapping WHERE google_conversation_id=?",
            [GOOGLE],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
        .parse()
        .unwrap();
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&fixture.client);
        server.sync(&fixture.sender);
    }
    let command = reviewed_send(&fixture, conversation);
    fixture
        .client
        .ingest_group_candidates(&snapshot(2, Vec::new()), now_ms())
        .unwrap();
    db.execute(
        "DELETE FROM rcs_group_mapping WHERE conversation_id=?",
        [conversation.to_string()],
    )
    .unwrap();
    db.execute(
        "DELETE FROM metadata WHERE k=?",
        [format!("rcs_link_owner_google:{conversation}")],
    )
    .unwrap();
    assert_eq!(
        fixture.client.begin_send_attempt(command).unwrap(),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::Withdrawn))
    );
    assert_eq!(
        fixture.client.group_send_reason(command).unwrap(),
        Some(SendRefusalReason::Withdrawn)
    );
    let link: (String, String) = db.query_row("SELECT link_state,link_writer_device_id FROM conversation_group_meta WHERE conversation_id=?", [conversation.to_string()], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    assert_eq!(
        link,
        ("withdrawn".into(), fixture.config.device_id.to_string())
    );
    assert_eq!(attempt_evidence(&db, command), None);
    assert_no_create_permit(&db, command);
}

#[test]
fn create_only_device_preserves_replayed_withdrawal() {
    let fixture = fixture(true);
    accept_carrier_route(&fixture);
    let (conversation, create_command) = group_send(&fixture, &[ALEX, SAM], false);
    // Queue a reviewed send before the withdrawal reaches the sender so the create-only
    // device must refuse both commands on its own side once the synced withdrawal arrives.
    let reviewed = reviewed_send_with_revision(&fixture, conversation, 1);
    let owner_config = config(
        &fixture._directory,
        "create-withdrawn-owner",
        &fixture.vault,
    );
    let owner = unlocked(&owner_config, &fixture.vault);
    publish_current_gateway(&owner, &owner_config);
    link_live(&owner, &owner_config);
    fixture.server.borrow_mut().sync(&owner);
    assert_eq!(
        owner
            .ingest_group_candidates(
                &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
                now_ms()
            )
            .unwrap()
            .linked,
        1
    );
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&owner);
        server.sync(&fixture.sender);
        server.sync(&fixture.client);
    }
    owner
        .ingest_group_candidates(&snapshot(2, Vec::new()), now_ms())
        .unwrap();
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&owner);
        server.sync(&fixture.sender);
        server.sync(&fixture.client);
    }
    let db = sqlcipher(&fixture.config.database_path);
    // The legacy request helper records command metadata, not a local create-state row.
    db.execute(
        "INSERT INTO rcs_group_create_ledger(conversation_id,command_id,state,attempted_at_ms) VALUES(?,?,?,?)",
        rusqlite::params![conversation.to_string(), CommandId::new().to_string(), "not_rcs", now_ms()],
    ).unwrap();
    assert_eq!(
        fixture.client.group_create_state(conversation).unwrap(),
        GroupCreateState::NotRcs
    );
    let mappings: i64 = db
        .query_row(
            "SELECT count(*) FROM rcs_group_mapping WHERE conversation_id=?",
            [conversation.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(mappings, 0);
    for command in [reviewed, create_command] {
        assert_eq!(
            fixture.client.begin_send_attempt(command).unwrap(),
            PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::Withdrawn))
        );
        assert_eq!(
            fixture.client.group_send_reason(command).unwrap(),
            Some(SendRefusalReason::Withdrawn)
        );
        assert_eq!(attempt_evidence(&db, command), None);
        assert_no_create_permit(&db, command);
        let state: String = db
            .query_row(
                "SELECT link_state FROM conversation_group_meta WHERE conversation_id=?",
                [conversation.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "withdrawn");
    }
}

#[test]
fn local_queue_refuses_when_withdrawn_mapping_has_new_owner() {
    let fixture = fixture(true);
    let (conversation, _) = group_send(&fixture, &[ALEX, SAM], false);
    fixture
        .client
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
            now_ms(),
        )
        .unwrap();
    fixture
        .client
        .ingest_group_candidates(&snapshot(2, Vec::new()), now_ms())
        .unwrap();
    let owner_config = config(&fixture._directory, "new-owner", &fixture.vault);
    let owner = unlocked(&owner_config, &fixture.vault);
    publish_current_gateway(&owner, &owner_config);
    link_live(&owner, &owner_config);
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&fixture.client);
        server.sync(&owner);
    }
    assert_eq!(
        owner
            .ingest_group_candidates(
                &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
                now_ms()
            )
            .unwrap()
            .linked,
        1
    );
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&owner);
        server.sync(&fixture.client);
    }
    let draft = fixture
        .client
        .create_compose_draft(Some(conversation))
        .unwrap();
    let draft = fixture
        .client
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "local reply".into(),
                recipients: vec![ALEX.into(), SAM.into()],
                attachment_ids: Vec::new(),
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: fixture.config.device_id,
                    subscription_id: "android-subscription-7".into(),
                }),
            },
        )
        .unwrap();
    let before = fixture.client.pending_outbox().unwrap();
    assert!(matches!(
        fixture
            .client
            .send_compose_draft(draft.draft_id, draft.revision),
        Err(Error::InvalidRequest("group route"))
    ));
    assert_eq!(fixture.client.pending_outbox().unwrap(), before);
}

#[test]
fn restored_owner_without_mapping_holds_until_fresh_discovery() {
    let fixture = fixture(true);
    accept_carrier_route(&fixture);
    fixture
        .client
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
            now_ms(),
        )
        .unwrap();
    let db = sqlcipher(&fixture.config.database_path);
    let conversation: ConversationId = db
        .query_row(
            "SELECT conversation_id FROM rcs_group_mapping WHERE google_conversation_id=?",
            [GOOGLE],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
        .parse()
        .unwrap();
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&fixture.client);
        server.sync(&fixture.sender);
    }
    let revision = fixture
        .sender
        .group_view(conversation)
        .unwrap()
        .unwrap()
        .member_revision;
    let draft = fixture
        .sender
        .save_new_compose_draft(ComposeDraftUpdate {
            group_name: None,
            text: "reviewed".into(),
            recipients: vec![ALEX.into(), SAM.into()],
            attachment_ids: Vec::new(),
            route: Some(GatewayRoute::Carrier {
                gateway_device_id: fixture.config.device_id,
                subscription_id: "android-subscription-7".into(),
            }),
        })
        .unwrap();
    let sender_db = sqlcipher(&fixture._directory.path().join("sender.db"));
    sender_db
        .execute(
            "UPDATE compose_drafts SET conversation_id=? WHERE draft_id=?",
            [conversation.to_string(), draft.draft_id.to_string()],
        )
        .unwrap();
    let command = fixture
        .sender
        .send_compose_draft_for_group(
            draft.draft_id,
            draft.revision,
            GroupDraftSend {
                group_name: None,
                expected_member_revision: Some(revision),
                group_create_confirm_duplicate: false,
            },
        )
        .unwrap()
        .command_id;
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&fixture.sender);
        server.sync(&fixture.client);
    }
    db.execute(
        "DELETE FROM rcs_group_mapping WHERE conversation_id=?",
        [conversation.to_string()],
    )
    .unwrap();
    db.execute(
        "DELETE FROM metadata WHERE k=?",
        [format!("rcs_link_owner_google:{conversation}")],
    )
    .unwrap();
    let before = fixture.client.pending_outbox().unwrap();
    assert!(matches!(
        fixture.client.begin_send_attempt(command).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    ));
    assert_eq!(attempt_evidence(&db, command), None);
    let link: (String, String) = db.query_row(
        "SELECT link_state,link_writer_device_id FROM conversation_group_meta WHERE conversation_id=?",
        [conversation.to_string()], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(link, ("live".into(), fixture.config.device_id.to_string()));
    assert_eq!(fixture.client.pending_outbox().unwrap(), before);
    fixture
        .client
        .ingest_group_candidates(
            &snapshot(2, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
            now_ms(),
        )
        .unwrap();
    let link: (String, String) = db.query_row(
        "SELECT link_state,link_writer_device_id FROM conversation_group_meta WHERE conversation_id=?",
        [conversation.to_string()], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(link, ("live".into(), fixture.config.device_id.to_string()));
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM rcs_group_mapping WHERE conversation_id=?",
            [conversation.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn accepted_reviewed_intent_holds_on_former_owner_after_transfer() {
    let fixture = fixture(true);
    let now = now_ms();
    fixture.client.capture_contact_book(&json!({
        "schema_version": 1,
        "book": {"id": "group-region", "owner_device_id": fixture.config.device_id.to_string(), "generation": "1", "state": "active", "region": "US"},
        "contacts": []
    }).to_string()).unwrap();
    fixture
        .client
        .verify_rcs_mapping(&observation(now), now)
        .unwrap();
    let (conversation, _) = group_send(&fixture, &[ALEX, SAM], false);
    fixture
        .client
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
            now_ms(),
        )
        .unwrap();
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&fixture.client);
        server.sync(&fixture.sender);
    }
    let revision = fixture
        .sender
        .group_view(conversation)
        .unwrap()
        .unwrap()
        .member_revision;
    let prior_draft = fixture
        .sender
        .create_compose_draft(Some(conversation))
        .unwrap();
    let prior_draft = fixture
        .sender
        .save_compose_draft(
            prior_draft.draft_id,
            prior_draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "prepared reply".into(),
                recipients: vec![ALEX.into(), SAM.into()],
                attachment_ids: Vec::new(),
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: fixture.config.device_id,
                    subscription_id: "android-subscription-7".into(),
                }),
            },
        )
        .unwrap();
    let prior_command = fixture
        .sender
        .send_compose_draft_for_group(
            prior_draft.draft_id,
            prior_draft.revision,
            GroupDraftSend {
                group_name: None,
                expected_member_revision: Some(revision),
                group_create_confirm_duplicate: false,
            },
        )
        .unwrap()
        .command_id;
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&fixture.sender);
        server.sync(&fixture.client);
    }
    let preparation = fixture
        .client
        .prepare_native_rcs_send(prior_command, now_ms())
        .unwrap();
    let draft = fixture
        .sender
        .create_compose_draft(Some(conversation))
        .unwrap();
    let draft = fixture
        .sender
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "accepted reply".into(),
                recipients: vec![ALEX.into(), SAM.into()],
                attachment_ids: Vec::new(),
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: fixture.config.device_id,
                    subscription_id: "android-subscription-7".into(),
                }),
            },
        )
        .unwrap();
    let sender_db = sqlcipher(&fixture._directory.path().join("sender.db"));
    sender_db.execute(
        "UPDATE draft_sync SET accepted_revision_id=?,pending_revision_id=NULL,authored_dirty=0 WHERE draft_id=?",
        [uuid::Uuid::new_v4().to_string(), draft.draft_id.to_string()],
    ).unwrap();
    let intent = fixture
        .sender
        .begin_draft_send_for_group(
            draft.draft_id,
            draft.revision,
            None,
            Some(GroupDraftSend {
                group_name: None,
                expected_member_revision: Some(revision),
                group_create_confirm_duplicate: false,
            }),
        )
        .unwrap()
        .remote
        .unwrap();
    let owner_config = config(&fixture._directory, "transfer-owner", &fixture.vault);
    let owner = unlocked(&owner_config, &fixture.vault);
    publish_current_gateway(&owner, &owner_config);
    link_live(&owner, &owner_config);
    let now = now_ms();
    owner.capture_contact_book(&json!({
        "schema_version": 1,
        "book": {"id": "owner-region", "owner_device_id": owner_config.device_id.to_string(), "generation": "1", "state": "active", "region": "US"},
        "contacts": []
    }).to_string()).unwrap();
    owner.verify_rcs_mapping(&observation(now), now).unwrap();
    fixture.server.borrow_mut().sync(&owner);
    let owner_time = now_ms();
    let mut owner_group = group_at(GOOGLE, &[ALEX, SAM], owner_time);
    // SHA-256/base64 of the sorted non-self roster joined by LF, as Go reports it.
    owner_group["member_digest"] = json!("PSAiqEbWevc5oKpr2C6qEpBEujL5NrymKbXns0rb5J0=");
    let report = owner
        .ingest_group_candidates(&snapshot(1, vec![owner_group]), owner_time)
        .unwrap();
    assert_eq!(report.linked, 1);
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&owner);
        server.sync(&fixture.client);
        server.sync(&fixture.sender);
    }
    let db = sqlcipher(&fixture.config.database_path);
    let mapping = || {
        db.query_row(
        "SELECT state,proof_observed_at_ms,updated_at_ms FROM rcs_group_mapping WHERE conversation_id=?",
        [conversation.to_string()],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
    ).unwrap()
    };
    let before_mapping = mapping();
    let later = now_ms() + 5_000;
    let mut proof = observation(later);
    proof.mapping_revision = revision;
    assert_eq!(
        fixture
            .client
            .verify_rcs_group_observation(&proof, later)
            .unwrap(),
        GroupProofOutcome::Refused
    );
    assert_eq!(mapping(), before_mapping);
    proof.participants.push(RcsParticipantObservation {
        identity: LEE.into(),
        google_participant_id: format!("p-{LEE}"),
        identifier_type: 1,
        is_visible: true,
        is_me: false,
    });
    assert_eq!(
        fixture
            .client
            .verify_rcs_group_observation(&proof, later)
            .unwrap(),
        GroupProofOutcome::Refused
    );
    assert_eq!(mapping(), before_mapping);
    fixture
        .sender
        .send_compose_draft_accepted(draft.draft_id, draft.revision, intent.command_id)
        .unwrap();
    let payload = fixture
        .sender
        .pending_outbox()
        .unwrap()
        .into_iter()
        .zip(common::decrypted_outbox(&fixture.sender, &fixture.vault))
        .find(|(envelope, _)| envelope.command_id == Some(intent.command_id))
        .map(|(_, payload)| payload)
        .unwrap();
    assert_eq!(payload["message"]["recipients"], json!([ALEX, SAM]));
    assert_eq!(payload["expected_member_revision"], json!(revision));
    assert!(payload.get("group_create").is_none_or(Value::is_null));
    let owner_revision = fixture
        .sender
        .group_view(conversation)
        .unwrap()
        .unwrap()
        .member_revision;
    let owner_draft = fixture
        .sender
        .create_compose_draft(Some(conversation))
        .unwrap();
    let owner_draft = fixture
        .sender
        .save_compose_draft(
            owner_draft.draft_id,
            owner_draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "owner reply".into(),
                recipients: vec![ALEX.into(), SAM.into()],
                attachment_ids: Vec::new(),
                route: Some(GatewayRoute::Carrier {
                    gateway_device_id: owner_config.device_id,
                    subscription_id: "android-subscription-7".into(),
                }),
            },
        )
        .unwrap();
    let owner_command = fixture
        .sender
        .send_compose_draft_for_group(
            owner_draft.draft_id,
            owner_draft.revision,
            GroupDraftSend {
                group_name: None,
                expected_member_revision: Some(owner_revision),
                group_create_confirm_duplicate: false,
            },
        )
        .unwrap()
        .command_id;
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&fixture.sender);
        server.sync(&fixture.client);
        server.sync(&owner);
    }
    let owner_preparation = owner
        .prepare_native_rcs_send(owner_command, now_ms())
        .unwrap();
    let mut owner_observation = observation(owner_time);
    owner_observation.mapping_revision = owner_revision;
    owner
        .begin_native_rcs_send(owner_preparation, &owner_observation, owner_time)
        .unwrap();
    assert!(matches!(
        fixture
            .client
            .begin_send_attempt(intent.command_id)
            .unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    ));
    assert!(matches!(
        fixture
            .client
            .begin_rcs_group_create(conversation, intent.command_id, now_ms()),
        Err(Error::InvalidRequest("group create not permitted"))
    ));
    assert!(matches!(
        fixture
            .client
            .prepare_native_rcs_send(intent.command_id, now_ms()),
        Err(Error::InvalidRequest("mapping unproven"))
    ));
    assert!(matches!(
        fixture
            .client
            .begin_native_rcs_send(preparation, &observation(now_ms()), now_ms()),
        Err(Error::InvalidRequest("mapping unproven"))
    ));
    let now = now_ms();
    fixture
        .client
        .record_rcs_link_lifecycle(RcsCapabilityState::Unlinked, false, false, false, now, now)
        .unwrap();
    fixture
        .client
        .record_rcs_explicit_unlink_completed(now, now)
        .unwrap();
    assert!(matches!(
        fixture
            .client
            .begin_send_attempt(intent.command_id)
            .unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    ));
    let db = sqlcipher(&fixture.config.database_path);
    assert_no_create_permit(&db, intent.command_id);
    assert_eq!(attempt_evidence(&db, intent.command_id), None);
    assert!(
        fixture
            .client
            .pending_commands()
            .unwrap()
            .iter()
            .any(|item| item.command_id == intent.command_id)
    );
}

#[test]
fn replayed_command_on_nonowner_waits_and_owner_keeps_group_policy() {
    let fixture = fixture(false);
    let owner_config = config(&fixture._directory, "owner-gateway", &fixture.vault);
    let owner = unlocked(&owner_config, &fixture.vault);
    publish_current_gateway(&owner, &owner_config);
    link_live(&owner, &owner_config);
    let report = owner
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
            now_ms(),
        )
        .unwrap();
    assert_eq!(report.created, 1);
    let conversation: ConversationId = sqlcipher(&owner_config.database_path)
        .query_row(
            "SELECT conversation_id FROM rcs_group_mapping WHERE google_conversation_id=?",
            [GOOGLE],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
        .parse()
        .unwrap();
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&owner);
        server.sync(&fixture.client);
    }
    assert_eq!(
        fixture
            .client
            .group_view(conversation)
            .unwrap()
            .unwrap()
            .state,
        GroupLinkState::Live
    );
    let message = || OutgoingMms {
        conversation_id: conversation,
        recipients: vec![ALEX.into(), SAM.into()],
        body: "replayed reply".into(),
        attachment_ids: Vec::new(),
        subject: None,
    };
    let wrong = fixture
        .sender
        .queue_mms(
            message(),
            GatewayRoute::Carrier {
                gateway_device_id: fixture.config.device_id,
                subscription_id: "sub-1".into(),
            },
        )
        .unwrap();
    let right = fixture
        .sender
        .queue_mms(
            message(),
            GatewayRoute::Carrier {
                gateway_device_id: owner_config.device_id,
                subscription_id: "sub-1".into(),
            },
        )
        .unwrap();
    {
        let mut server = fixture.server.borrow_mut();
        server.upload(&fixture.sender);
        server.sync(&fixture.client);
        server.sync(&owner);
    }
    assert!(matches!(
        fixture
            .client
            .begin_rcs_group_create(conversation, wrong.command_id, now_ms()),
        Err(Error::InvalidRequest("group create not permitted"))
    ));
    assert!(matches!(
        fixture.client.begin_send_attempt(wrong.command_id).unwrap(),
        PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
    ));
    assert!(matches!(
        owner.begin_send_attempt(right.command_id).unwrap(),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::UpdateRequired))
    ));
    let owner_db = sqlcipher(&owner_config.database_path);
    let retired: bool = owner_db
        .query_row(
            "SELECT retired FROM command_ledger WHERE command_id=?",
            [right.command_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(retired);
    assert!(
        !owner
            .pending_commands()
            .unwrap()
            .iter()
            .any(|c| c.command_id == right.command_id)
    );
    assert!(
        !owner
            .pending_automatic_commands()
            .unwrap()
            .iter()
            .any(|c| c.command_id == right.command_id)
    );
    assert!(
        !owner
            .pending_native_rcs_commands()
            .unwrap()
            .iter()
            .any(|c| c.command_id == right.command_id)
    );
    let outbox: i64 = owner_db
        .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        owner.begin_send_attempt(right.command_id).unwrap(),
        PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::UpdateRequired))
    );
    assert_eq!(
        owner
            .begin_automatic_send_attempt(right.command_id, None, now_ms())
            .unwrap(),
        peppy_client_core::AutomaticPermitDecision::Blocked(PermitBlock::GroupRefused(
            SendRefusalReason::UpdateRequired
        ))
    );
    assert_eq!(
        owner_db
            .query_row("SELECT COUNT(*) FROM outbox", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        outbox
    );
    assert_no_create_permit(&sqlcipher(&fixture.config.database_path), wrong.command_id);
    assert_eq!(
        attempt_evidence(&sqlcipher(&fixture.config.database_path), wrong.command_id),
        None
    );
    assert!(
        fixture
            .client
            .pending_commands()
            .unwrap()
            .iter()
            .any(|item| item.command_id == wrong.command_id)
    );
}

fn assert_no_create_permit(db: &Connection, command: CommandId) {
    let count: i64 = db.query_row(
        "SELECT (SELECT count(*) FROM rcs_group_create_permits WHERE command_id=?) + (SELECT count(*) FROM rcs_group_create_ledger WHERE command_id=? AND state='begun')",
        [command.to_string(), command.to_string()],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 0);
}

fn attempt_evidence(db: &Connection, command: CommandId) -> Option<String> {
    db.query_row(
        "SELECT state FROM attempts WHERE command_id=?",
        [command.to_string()],
        |row| row.get(0),
    )
    .optional()
    .unwrap()
}

fn terminal_reason(db: &Connection, command: CommandId) -> Option<String> {
    db.query_row(
        "SELECT reason FROM rcs_group_create_terminal WHERE command_id=?",
        [command.to_string()],
        |row| row.get(0),
    )
    .optional()
    .unwrap()
}

// Regression for review exception E2.
#[test]
fn restore_guard_prevents_create_without_consuming_evidence() {
    let fixture = fixture(true);
    let (conversation, command) = group_send(&fixture, &[ALEX, SAM], false);
    let db = sqlcipher(&fixture.config.database_path);
    let outbox = fixture.client.pending_outbox().unwrap();
    let attempts = attempt_evidence(&db, command);
    assert_eq!(attempts, None);
    assert_eq!(terminal_reason(&db, command), None);
    db.execute("INSERT INTO metadata(k,v) VALUES('restore_guard','1')", [])
        .unwrap();
    assert!(matches!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms()),
        Err(Error::InvalidRequest("restore guarded"))
    ));
    assert_no_create_permit(&db, command);
    assert_eq!(terminal_reason(&db, command), None);
    assert_eq!(attempt_evidence(&db, command), attempts);
    assert_eq!(fixture.client.pending_outbox().unwrap(), outbox);
}

// Regression for review exception E2.
#[test]
fn existing_attempt_prevents_create_without_consuming_evidence() {
    let fixture = fixture(true);
    let (conversation, command) = group_send(&fixture, &[ALEX, SAM], false);
    let db = sqlcipher(&fixture.config.database_path);
    db.execute(
        "INSERT INTO attempts(command_id,state) VALUES(?,'sent')",
        [command.to_string()],
    )
    .unwrap();
    let outbox = fixture.client.pending_outbox().unwrap();
    let attempts = attempt_evidence(&db, command);
    assert_eq!(attempts.as_deref(), Some("sent"));
    assert_eq!(terminal_reason(&db, command), None);
    assert!(matches!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms()),
        Err(Error::AlreadyAttempted(SendState::Sent))
    ));
    assert_no_create_permit(&db, command);
    assert_eq!(terminal_reason(&db, command), None);
    assert_eq!(attempt_evidence(&db, command), attempts);
    assert_eq!(fixture.client.pending_outbox().unwrap(), outbox);
}

// Regression for review exception E2.
#[test]
fn cancellation_fences_create_after_listing() {
    for state in ["requested", "confirmed"] {
        let fixture = fixture(true);
        let (conversation, command) = group_send(&fixture, &[ALEX, SAM], false);
        assert!(
            fixture
                .client
                .pending_commands()
                .unwrap()
                .iter()
                .any(|item| item.command_id == command)
        );
        let db = sqlcipher(&fixture.config.database_path);
        db.execute(
            "INSERT INTO send_cancellations(message_id,command_id,target_gateway_id,state) VALUES(?,?,?,?)",
            [MessageId::new().to_string(), command.to_string(), fixture.config.device_id.to_string(), state.to_string()],
        ).unwrap();
        assert!(matches!(
            fixture
                .client
                .begin_rcs_group_create(conversation, command, now_ms()),
            Err(Error::InvalidRequest("send cancellation requested"))
        ));
        assert_no_create_permit(&db, command);
    }
}

// Regression for review exception E2.
#[test]
fn historical_and_stale_commands_cannot_create() {
    for (historical, epoch) in [(true, 1), (false, 0)] {
        let fixture = fixture(true);
        let (conversation, command) = group_send(&fixture, &[ALEX, SAM], false);
        let db = sqlcipher(&fixture.config.database_path);
        db.execute(
            "UPDATE command_ledger SET historical=?,key_epoch=? WHERE command_id=?",
            rusqlite::params![historical, epoch, command.to_string()],
        )
        .unwrap();
        assert!(
            fixture
                .client
                .begin_rcs_group_create(conversation, command, now_ms())
                .is_err()
        );
        assert_no_create_permit(&db, command);
    }
}

// Regression for review exception E2.
#[test]
fn changed_roster_refuses_create() {
    let fixture = fixture(true);
    let (conversation, command) = group_send(&fixture, &[ALEX, SAM], false);
    let db = sqlcipher(&fixture.config.database_path);
    db.execute("UPDATE conversation_group_members SET canonical_address=? WHERE conversation_id=? AND canonical_address=?",
        [LEE.to_string(), conversation.to_string(), SAM.to_string()]).unwrap();
    assert_eq!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms())
            .unwrap(),
        GroupCreateBegin::Refused(SendRefusalReason::MembersChanged)
    );
    assert_no_create_permit(&db, command);
    assert_eq!(
        terminal_reason(&db, command).as_deref(),
        Some("members_changed")
    );
    db.execute("UPDATE conversation_group_members SET canonical_address=? WHERE conversation_id=? AND canonical_address=?",
        [SAM.to_string(), conversation.to_string(), LEE.to_string()]).unwrap();
    assert_eq!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms())
            .unwrap(),
        GroupCreateBegin::Refused(SendRefusalReason::MembersChanged)
    );
    assert_no_create_permit(&db, command);
    assert_eq!(
        terminal_reason(&db, command).as_deref(),
        Some("members_changed")
    );
}

// Regression for review exception E2.
#[test]
fn changed_member_revision_refuses_create() {
    let fixture = fixture(true);
    let (conversation, command) = group_send(&fixture, &[ALEX, SAM], false);
    let db = sqlcipher(&fixture.config.database_path);
    let revision: u64 = db
        .query_row(
            "SELECT member_revision FROM conversation_group_meta WHERE conversation_id=?",
            [conversation.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    db.execute(
        "UPDATE metadata SET v=? WHERE k=?",
        [
            json!({"group_create":{"name":"Weekend"},"expected_member_revision":999}).to_string(),
            format!("rcs_group_send_v1/{command}"),
        ],
    )
    .unwrap();
    assert_eq!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms())
            .unwrap(),
        GroupCreateBegin::Refused(SendRefusalReason::MembersChanged)
    );
    assert_no_create_permit(&db, command);
    assert_eq!(
        terminal_reason(&db, command).as_deref(),
        Some("members_changed")
    );
    db.execute(
        "UPDATE metadata SET v=? WHERE k=?",
        [
            json!({"group_create":{"name":"Weekend"},"expected_member_revision":revision})
                .to_string(),
            format!("rcs_group_send_v1/{command}"),
        ],
    )
    .unwrap();
    assert_eq!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms())
            .unwrap(),
        GroupCreateBegin::Refused(SendRefusalReason::MembersChanged)
    );
    assert_no_create_permit(&db, command);
    assert_eq!(
        terminal_reason(&db, command).as_deref(),
        Some("members_changed")
    );
}

fn record_create_request(fixture: &Fixture, command: CommandId, confirm_duplicate: bool) {
    let mut request = json!({"name": "Weekend"});
    if confirm_duplicate {
        request["confirm_duplicate"] = json!(true);
    }
    sqlcipher(&fixture.config.database_path)
        .execute(
            "INSERT INTO metadata(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=excluded.v",
            [
                format!("rcs_group_send_v1/{command}"),
                json!({"group_create": request}).to_string(),
            ],
        )
        .unwrap();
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

/// Google's view of one group: this gateway plus the given visible non-self numbers.
fn group_at(id: &str, others: &[&str], last_message_ms: i64) -> Value {
    let mut participants = vec![participant(SELF, true)];
    participants.extend(others.iter().map(|number| participant(number, false)));
    json!({
        "google_conversation_id": id,
        "conversation_type": 2,
        "conversation_status": 1,
        "classification": "eligible",
        "group": true,
        "visible_non_self_count": others.len(),
        "last_message_ms": last_message_ms,
        "participants": participants,
        "name": "Weekend",
        "is_group_chat": true,
        "read_only": false,
        "invisible_participant_count": 0,
        "member_digest": format!("digest-{id}-{}", others.len()),
    })
}

fn snapshot(revision: u64, conversations: Vec<Value>) -> String {
    json!({
        "code": "conversation_candidate_snapshot",
        "snapshot_token": format!("1:2:{revision}"),
        "generation": 1,
        "stream_epoch": 2,
        "revision": revision,
        "run_incarnation": "run",
        "pairing_evidence_id": "pairing",
        "complete": true,
        "conversations": conversations,
    })
    .to_string()
}

fn begin(fixture: &Fixture, conversation: ConversationId, command: CommandId) -> GroupCreateBegin {
    fixture
        .client
        .begin_rcs_group_create(conversation, command, now_ms())
        .unwrap()
}

fn permit(
    fixture: &Fixture,
    conversation: ConversationId,
    command: CommandId,
) -> GroupCreatePermit {
    match begin(fixture, conversation, command) {
        GroupCreateBegin::Permit(permit) => permit,
        other => panic!("expected a permit, got {other:?}"),
    }
}

fn refused(
    fixture: &Fixture,
    conversation: ConversationId,
    command: CommandId,
) -> SendRefusalReason {
    match begin(fixture, conversation, command) {
        GroupCreateBegin::Refused(reason) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn answer(fixture: &Fixture, command: CommandId, json: &str) -> GroupCreateOutcome {
    fixture
        .client
        .commit_rcs_group_create(command, json)
        .unwrap()
}

#[test]
fn a_create_permit_is_issued_only_while_the_link_is_live() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    let issued = permit(&live, conversation, command);
    assert_eq!(issued.numbers, vec![ALEX.to_owned(), SAM.to_owned()]);
    assert_eq!(issued.name.as_deref(), Some("Weekend"));

    let unlinked = fixture(false);
    let (conversation, command) = group_send(&unlinked, &[ALEX, SAM], false);
    assert!(
        unlinked
            .client
            .begin_rcs_group_create(conversation, command, now_ms())
            .is_err(),
        "a group send without a Live link must not create"
    );
    assert_eq!(
        unlinked.client.group_create_state(conversation).unwrap(),
        GroupCreateState::None
    );
}

#[test]
fn a_one_to_one_send_never_creates_a_group() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX], false);
    assert!(
        live.client
            .begin_rcs_group_create(conversation, command, now_ms())
            .is_err()
    );
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::None
    );
    assert!(live.client.group_view(conversation).unwrap().is_none());
}

#[test]
fn an_unknown_create_blocks_a_second_create_until_it_is_confirmed() {
    let live = fixture(true);
    let (conversation, first) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, first);
    assert_eq!(
        answer(&live, first, r#"{"code":"unknown"}"#),
        GroupCreateOutcome::Unknown
    );
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
    let view = live.client.group_view(conversation).unwrap().unwrap();
    assert!(!view.can_create);
    assert!(view.create_needs_confirmation);

    let (_, second) = group_send(&live, &[ALEX, SAM], false);
    assert_eq!(
        refused(&live, conversation, second),
        SendRefusalReason::CreateUnconfirmed
    );
    let (_, confirmed) = group_send(&live, &[ALEX, SAM], true);
    permit(&live, conversation, confirmed);
}

#[test]
fn a_created_group_links_on_the_next_snapshot_with_the_composer_revision() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    assert_eq!(
        answer(
            &live,
            command,
            &format!(r#"{{"code":"created_rcs_group","google_conversation_id":"{GOOGLE}"}}"#)
        ),
        GroupCreateOutcome::Pending
    );
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Pending
    );
    assert_eq!(
        live.client
            .proved_group_member_revision(conversation)
            .unwrap(),
        None
    );

    let report = live
        .client
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
            now_ms(),
        )
        .unwrap();
    assert_eq!(report.linked, 1);
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Linked
    );
    let view = live.client.group_view(conversation).unwrap().unwrap();
    assert_eq!(view.state, GroupLinkState::Live);
    assert!(!view.can_create);
    // The revision the composer showed is the one the proof carries, so the first send can pass.
    assert_eq!(
        live.client
            .proved_group_member_revision(conversation)
            .unwrap(),
        Some(view.member_revision)
    );
}

#[test]
fn an_existing_rcs_group_links_the_same_way() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    answer(
        &live,
        command,
        &format!(r#"{{"code":"existing_rcs_group","google_conversation_id":"{GOOGLE}"}}"#),
    );
    let report = live
        .client
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], now_ms())]),
            now_ms(),
        )
        .unwrap();
    assert_eq!(report.linked, 1);
    assert_eq!(
        live.client.group_view(conversation).unwrap().unwrap().state,
        GroupLinkState::Live
    );
}

#[test]
fn a_group_that_is_not_rcs_goes_to_mms_and_offers_no_further_create() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    assert_eq!(
        answer(&live, command, r#"{"code":"not_rcs"}"#),
        GroupCreateOutcome::NotRcs
    );
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::NotRcs
    );
    let view = live.client.group_view(conversation).unwrap().unwrap();
    assert!(!view.can_create);
    assert!(!view.create_needs_confirmation);
    // A later message is no create request: begin declines, and the MMS rules apply.
    let (_, later) = group_send(&live, &[ALEX, SAM], false);
    assert!(
        live.client
            .begin_rcs_group_create(conversation, later, now_ms())
            .is_err()
    );
}

#[test]
fn a_created_group_with_other_members_is_refused_and_never_linked() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    answer(
        &live,
        command,
        &format!(r#"{{"code":"created_rcs_group","google_conversation_id":"{GOOGLE}"}}"#),
    );
    let report = live
        .client
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, LEE], now_ms())]),
            now_ms(),
        )
        .unwrap();
    assert_eq!(report.conflicts, 1);
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Refused(SendRefusalReason::MembersChanged)
    );
    assert_eq!(
        live.client
            .proved_group_member_revision(conversation)
            .unwrap(),
        None
    );
}

#[test]
fn a_create_answer_that_is_not_recognised_is_unknown() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    assert_eq!(
        answer(&live, command, r#"{"code":"created_rcs_group"}"#),
        GroupCreateOutcome::Unknown
    );
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
}

#[test]
fn an_unknown_create_reconciles_to_one_newer_matching_group() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    answer(&live, command, r#"{"code":"unknown"}"#);
    let newer = now_ms() + 60_000;
    let report = live
        .client
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], newer)]),
            now_ms(),
        )
        .unwrap();
    assert_eq!(report.linked, 1);
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Linked
    );
    assert_eq!(
        live.client.group_view(conversation).unwrap().unwrap().state,
        GroupLinkState::Live
    );
}

#[test]
fn an_unknown_create_stays_unknown_when_a_complete_snapshot_has_no_match() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    answer(&live, command, r#"{"code":"unknown"}"#);
    live.client
        .ingest_group_candidates(&snapshot(1, vec![]), now_ms())
        .unwrap();
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
    let view = live.client.group_view(conversation).unwrap().unwrap();
    assert!(!view.can_create);
    assert!(view.create_needs_confirmation);
}

#[test]
fn an_unknown_create_is_never_permitted_again_by_its_own_command_or_empty_snapshots() {
    let live = fixture(true);
    let (conversation, consumed) = group_send(&live, &[ALEX, SAM], true);
    permit(&live, conversation, consumed);
    answer(&live, consumed, r#"{"code":"unknown"}"#);
    // Wakes: stale, empty, and unprovable snapshots, each followed by the same command again.
    for revision in 1..=3 {
        live.client
            .ingest_group_candidates(&snapshot(revision, vec![]), now_ms())
            .unwrap();
        assert_eq!(
            refused(&live, conversation, consumed),
            SendRefusalReason::CreateUnconfirmed
        );
    }
    // An exact-roster group older than the attempt is unresolved, not evidence of absence.
    let old = group_at(GOOGLE, &[ALEX, SAM], 0);
    live.client
        .ingest_group_candidates(&snapshot(4, vec![old]), now_ms())
        .unwrap();
    assert_eq!(
        refused(&live, conversation, consumed),
        SendRefusalReason::CreateUnconfirmed
    );
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
}

#[test]
fn a_confirmed_duplicate_permits_one_new_create_and_the_consumed_command_never_repeats() {
    let live = fixture(true);
    let (conversation, first) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, first);
    answer(&live, first, r#"{"code":"unknown"}"#);
    let (_, confirmed) = group_send(&live, &[ALEX, SAM], true);
    permit(&live, conversation, confirmed);
    answer(&live, confirmed, r#"{"code":"unknown"}"#);
    // The second create is now the unknown one; neither consumed command may create again.
    assert_eq!(
        refused(&live, conversation, first),
        SendRefusalReason::CreateUnconfirmed
    );
    assert_eq!(
        refused(&live, conversation, confirmed),
        SendRefusalReason::CreateUnconfirmed
    );
}

#[test]
fn a_begun_create_is_never_converted_by_ordinary_admission() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    // Carrier admission of another group text while Google is still answering.
    let (_, other) = group_send(&live, &[ALEX, SAM], false);
    assert!(
        live.client
            .begin_rcs_group_create(conversation, other, now_ms())
            .is_err(),
        "a begun create blocks a second permit while it is in progress"
    );
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Begun
    );
    assert_eq!(
        answer(
            &live,
            command,
            &format!(r#"{{"code":"created_rcs_group","google_conversation_id":"{GOOGLE}"}}"#)
        ),
        GroupCreateOutcome::Pending,
        "the in-flight create commits exactly once"
    );
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Pending
    );
}

#[test]
fn a_begun_create_left_by_an_earlier_process_becomes_unknown_at_the_recovery_boundary() {
    let mut live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    let config = live.config.clone();
    // Reopening inside the same process is not a recovery boundary: the create is still in flight.
    let same_process = live.client;
    drop(same_process);
    live.client = open(&config);
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Begun
    );
    // A row owned by an earlier process was interrupted: it is unknown and blocks the old command.
    sqlcipher(&config.database_path)
        .execute(
            "UPDATE rcs_group_create_ledger SET owner_token='earlier-process' WHERE conversation_id=?",
            [conversation.to_string()],
        )
        .unwrap();
    let previous = live.client;
    drop(previous);
    live.client = open(&config);
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
    assert_eq!(
        refused(&live, conversation, command),
        SendRefusalReason::CreateUnconfirmed
    );
}

#[test]
fn an_unknown_create_stays_unknown_when_two_newer_groups_match() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    answer(&live, command, r#"{"code":"unknown"}"#);
    let newer = now_ms() + 60_000;
    let report = live
        .client
        .ingest_group_candidates(
            &snapshot(
                1,
                vec![
                    group_at(GOOGLE, &[ALEX, SAM], newer),
                    group_at(OTHER_GOOGLE, &[ALEX, SAM], newer),
                ],
            ),
            now_ms(),
        )
        .unwrap();
    assert_eq!(report.linked, 0);
    assert!(report.conflicts >= 1);
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
    assert!(
        live.client
            .group_view(conversation)
            .unwrap()
            .unwrap()
            .create_needs_confirmation
    );
}

#[test]
fn a_failed_result_commit_stays_awaiting_settlement_until_it_is_settled_explicitly() {
    let mut live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    // Google has answered, but the durable result commit fails.
    sqlcipher(&live.config.database_path)
        .execute_batch(
            "CREATE TRIGGER fail_result_commit BEFORE UPDATE ON rcs_group_create_ledger BEGIN SELECT RAISE(ABORT,'commit failed'); END;",
        )
        .unwrap();
    assert!(
        live.client
            .commit_rcs_group_create(command, r#"{"code":"unknown"}"#)
            .is_err()
    );
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Begun
    );
    // Ordinary admission neither interrupts the create nor settles it.
    let (_, other) = group_send(&live, &[ALEX, SAM], false);
    assert!(
        live.client
            .begin_rcs_group_create(conversation, other, now_ms())
            .is_err(),
        "a begun create blocks a second permit while it awaits settlement"
    );
    assert!(live.client.settle_rcs_group_create(command).is_err());

    // A reopen in this process keeps the unfinished settlement while the database still refuses it.
    let config = live.config.clone();
    let previous = live.client;
    drop(previous);
    live.client = open(&config);
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Begun
    );

    // Once writes succeed, the explicit settlement persists unknown; Google is never called again.
    sqlcipher(&config.database_path)
        .execute_batch("DROP TRIGGER fail_result_commit;")
        .unwrap();
    live.client.settle_rcs_group_create(command).unwrap();
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
    // Settled state survives a reopen, and the unfinished command stays terminal.
    let previous = live.client;
    drop(previous);
    live.client = unlocked(&config, &live.vault);
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
    assert_eq!(
        refused(&live, conversation, command),
        SendRefusalReason::CreateUnconfirmed
    );
    // Only a settled create can be confirmed as a duplicate by a new command.
    let (_, confirmed) = group_send(&live, &[ALEX, SAM], true);
    permit(&live, conversation, confirmed);
}

#[test]
fn a_settled_create_rejects_further_settlement_of_the_same_command() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    sqlcipher(&live.config.database_path)
        .execute_batch(
            "CREATE TRIGGER fail_result_commit BEFORE UPDATE ON rcs_group_create_ledger BEGIN SELECT RAISE(ABORT,'commit failed'); END;",
        )
        .unwrap();
    assert!(
        live.client
            .commit_rcs_group_create(command, r#"{"code":"unknown"}"#)
            .is_err()
    );
    sqlcipher(&live.config.database_path)
        .execute_batch("DROP TRIGGER fail_result_commit;")
        .unwrap();
    live.client.settle_rcs_group_create(command).unwrap();
    // The retained entry was released: a second settlement is not a retained one and is refused.
    assert!(live.client.settle_rcs_group_create(command).is_err());
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
}

#[test]
fn an_interrupted_create_whose_terminal_insert_aborts_stays_excluded_after_reconciliation() {
    let mut live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    let config = live.config.clone();
    // The earlier process dies with its create in flight. Recovery's terminal insert then fails.
    sqlcipher(&config.database_path)
        .execute(
            "UPDATE rcs_group_create_ledger SET owner_token='earlier-process' WHERE conversation_id=?",
            [conversation.to_string()],
        )
        .unwrap();
    sqlcipher(&config.database_path)
        .execute_batch(
            "CREATE TRIGGER fail_terminal_insert BEFORE INSERT ON rcs_group_create_terminal BEGIN SELECT RAISE(ABORT,'terminal insert failed'); END;",
        )
        .unwrap();
    let previous = live.client;
    drop(previous);
    // Recovery is one transaction: when its terminal row cannot commit, nothing it changed commits.
    assert!(Client::open(config.clone(), DatabaseKey::new(&DB_KEY).unwrap()).is_err());
    sqlcipher(&config.database_path)
        .execute_batch("DROP TRIGGER fail_terminal_insert;")
        .unwrap();

    live.client = unlocked(&config, &live.vault);
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
    assert_eq!(
        refused(&live, conversation, command),
        SendRefusalReason::CreateUnconfirmed
    );
    // A positive reconciliation links the group, but the old command stays excluded.
    let newer = now_ms() + 60_000;
    let report = live
        .client
        .ingest_group_candidates(
            &snapshot(1, vec![group_at(GOOGLE, &[ALEX, SAM], newer)]),
            now_ms(),
        )
        .unwrap();
    assert_eq!(report.linked, 1);
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Linked
    );
    assert_eq!(
        refused(&live, conversation, command),
        SendRefusalReason::CreateUnconfirmed
    );
}

#[test]
fn a_retained_settlement_is_retried_at_the_next_gateway_boundary_on_a_live_client() {
    let live = fixture(true);
    let (conversation, command) = group_send(&live, &[ALEX, SAM], false);
    permit(&live, conversation, command);
    // An active create of another group in this process must be untouched by the retry.
    let (active, active_command) = group_send(&live, &[SAM, LEE], false);
    permit(&live, active, active_command);
    // The result commit fails, and so does its immediate settlement.
    sqlcipher(&live.config.database_path)
        .execute_batch(
            "CREATE TRIGGER fail_result_commit BEFORE UPDATE ON rcs_group_create_ledger BEGIN SELECT RAISE(ABORT,'commit failed'); END;",
        )
        .unwrap();
    assert!(
        live.client
            .commit_rcs_group_create(command, r#"{"code":"unknown"}"#)
            .is_err()
    );
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Begun
    );
    // The database recovers while this live client handle is retained.
    sqlcipher(&live.config.database_path)
        .execute_batch("DROP TRIGGER fail_result_commit;")
        .unwrap();
    // The next create pass on this handle is the retry boundary: it settles without calling Google.
    let (_, next) = group_send(&live, &[ALEX, SAM], false);
    assert_eq!(
        refused(&live, conversation, next),
        SendRefusalReason::CreateUnconfirmed
    );
    assert_eq!(
        live.client.group_create_state(conversation).unwrap(),
        GroupCreateState::Unknown
    );
    assert_eq!(
        refused(&live, conversation, command),
        SendRefusalReason::CreateUnconfirmed
    );
    assert!(
        live.client.settle_rcs_group_create(command).is_err(),
        "the retry released the retained entry"
    );
    assert_eq!(
        live.client.group_create_state(active).unwrap(),
        GroupCreateState::Begun
    );
}

#[test]
fn retired_group_create_enforces_conversation_and_eligibility_before_repeating_refusal() {
    let fixture = fixture(true);
    let (conversation, command) = group_send(&fixture, &[ALEX, SAM], false);
    let other_conversation = ConversationId::new();
    let db = sqlcipher(&fixture.config.database_path);
    // Simulate a command retired only via group send_reason (no rcs_group_create_terminal row).
    db.execute(
        "UPDATE command_ledger SET retired=1 WHERE command_id=?",
        [command.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT OR REPLACE INTO metadata(k,v) VALUES(?,?)",
        rusqlite::params![
            format!("rcs_group_send_reason_v1/{command}"),
            "\"members_changed\""
        ],
    )
    .unwrap();
    assert!(matches!(
        fixture
            .client
            .begin_rcs_group_create(other_conversation, command, now_ms()),
        Err(Error::InvalidRequest("group create not permitted"))
    ));
    assert_eq!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms())
            .unwrap(),
        GroupCreateBegin::Refused(SendRefusalReason::MembersChanged)
    );
    assert_no_create_permit(&db, command);

    db.execute(
        "UPDATE command_ledger SET historical=1 WHERE command_id=?",
        [command.to_string()],
    )
    .unwrap();
    assert!(matches!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms()),
        Err(Error::InvalidRequest("historical command"))
    ));
    db.execute(
        "UPDATE command_ledger SET historical=0, key_epoch=key_epoch-1 WHERE command_id=?",
        [command.to_string()],
    )
    .unwrap();
    assert!(matches!(
        fixture
            .client
            .begin_rcs_group_create(conversation, command, now_ms()),
        Err(Error::InvalidRequest("stale epoch"))
    ));
}
