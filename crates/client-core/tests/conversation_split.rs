use crate::common;
use crate::common::*;
use peppy_crypto::{
    EncryptedEnvelope, KeyPurpose, decrypt, derive_purpose_key, derive_root_key, encrypt,
};
use serde_json::json;
use std::collections::BTreeSet;
use tempfile::TempDir;

const ADDRESS: &str = "+14155552671";

fn incoming(body: &str, provider_id: &str) -> IncomingSms {
    let mut sms = common::incoming(body, provider_id);
    sms.sender_address = ADDRESS.into();
    sms
}

fn sms_row(id: &str, body: &str, at: i64, direction: Direction) -> SmsAcquisitionInput {
    SmsAcquisitionInput {
        source: SmsSource {
            source_generation: "install".into(),
            subscription_id: "sim-1".into(),
            provider_message_id: id.into(),
            provider_thread_id: Some("thread-1".into()),
            broadcast_id: None,
        },
        direction,
        sender_address: (direction == Direction::Incoming).then(|| ADDRESS.into()),
        recipients: if direction == Direction::Outgoing {
            vec![ADDRESS.into()]
        } else {
            vec![]
        },
        body: body.into(),
        imported: false,
        sent_at_ms: Some(at),
        date_sent_ms: Some(at),
        creator: None,
        provider_read: None,
        source_row_fingerprint: format!("{id}:{at}"),
    }
}

fn capture_sms(client: &Client, row: SmsAcquisitionInput) -> Captured {
    let acquisition = client.begin_sms_acquisition(row).unwrap();
    client
        .complete_sms_acquisition(&acquisition.acquisition_id)
        .unwrap()
}

fn converge(client: &Client) {
    for _ in 0..1000 {
        if !client.converge_conversations(16).unwrap() {
            return;
        }
    }
    panic!("conversation convergence did not finish");
}

fn message_ids(client: &Client, conversation: ConversationId) -> BTreeSet<String> {
    let page = client.messages_page(conversation, None, 100).unwrap();
    assert!(!page.has_more);
    page.messages
        .into_iter()
        .map(|message| message.payload.record.message_id.to_string())
        .collect()
}

fn explicitly_captured(
    client: &Client,
    id: ConversationId,
    body: &str,
    provider: &str,
) -> Captured {
    let mut sms = incoming(body, provider);
    sms.conversation_id = Some(id);
    client.capture_incoming(sms).unwrap()
}

#[test]
fn mms_first_broadcast_and_provider_share_a_conversation() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let at = 1_700_000_000_000;
    let mms = client
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "install".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: "mms-1".into(),
                provider_thread_id: Some("thread-1".into()),
            },
            direction: Direction::Incoming,
            sender_address: Some(ADDRESS.into()),
            recipients: vec![],
            subject: Some("subject".into()),
            body: "mms body".into(),
            imported: false,
            observed_at_ms: at,
            provider_read: None,
            transaction_id: None,
        })
        .unwrap();
    let mms = client
        .complete_mms_acquisition(&mms.acquisition_id)
        .unwrap();
    let broadcast = client
        .capture_incoming_broadcast(
            incoming("live", "broadcast-1"),
            Some(at + 1_000),
            Some(at + 1_000),
        )
        .unwrap();
    let outgoing = capture_sms(
        &client,
        sms_row("out", "outgoing", at + 2_000, Direction::Outgoing),
    );
    let copy = capture_sms(
        &client,
        sms_row("provider", "live", at + 1_000, Direction::Incoming),
    );
    assert!(copy.duplicate);
    assert_eq!(copy.message_id, broadcast.message_id);
    assert_eq!(mms.conversation_id, broadcast.conversation_id);
    assert_eq!(outgoing.conversation_id, broadcast.conversation_id);
    assert_eq!(client.list_conversations().unwrap().len(), 1);
    assert_eq!(
        message_ids(&client, broadcast.conversation_id),
        [
            mms.message_id.to_string(),
            broadcast.message_id.to_string(),
            outgoing.message_id.to_string()
        ]
        .into_iter()
        .collect()
    );
}

#[test]
fn reservation_then_broadcast_keeps_the_thread_route() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let at = 1_700_000_000_000;
    let reserved = client
        .begin_sms_acquisition(sms_row("provider", "live", at, Direction::Incoming))
        .unwrap();
    let broadcast = client
        .capture_incoming_broadcast(incoming("live", "broadcast"), Some(at), Some(at))
        .unwrap();
    let completed = client
        .complete_sms_acquisition(&reserved.acquisition_id)
        .unwrap();
    let outgoing = capture_sms(
        &client,
        sms_row("out", "outgoing", at + 1_000, Direction::Outgoing),
    );
    assert_eq!(completed.message_id, broadcast.message_id);
    assert_eq!(outgoing.conversation_id, broadcast.conversation_id);
    assert_eq!(client.list_conversations().unwrap().len(), 1);
    assert_eq!(
        message_ids(&client, broadcast.conversation_id),
        [
            broadcast.message_id.to_string(),
            outgoing.message_id.to_string()
        ]
        .into_iter()
        .collect()
    );
}

#[test]
fn late_history_merges_messages_unread_and_redirects_to_lowest_id() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let old = unlocked(&config(&dir, "old", &vault), &vault);
    let new = unlocked(&config(&dir, "new", &vault), &vault);
    let ids = [
        ConversationId::new(),
        ConversationId::new(),
        ConversationId::new(),
    ];
    let a = explicitly_captured(&old, ids[0], "old history", "old");
    let b = explicitly_captured(&new, ids[1], "new one", "new-1");
    let c = explicitly_captured(&new, ids[2], "new two", "new-2");
    let mut server = Server::default();
    server.upload(&old);
    server.sync(&new);
    converge(&new);
    let survivor = *ids.iter().min_by_key(|id| id.to_string()).unwrap();
    assert_eq!(new.list_conversations().unwrap().len(), 1);
    assert_eq!(
        message_ids(&new, survivor),
        [
            a.message_id.to_string(),
            b.message_id.to_string(),
            c.message_id.to_string()
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(new.unread_count(survivor).unwrap(), 3);
    for source in ids.into_iter().filter(|id| *id != survivor) {
        assert_eq!(new.conversation_redirect(source).unwrap(), Some(survivor));
    }
}

#[test]
fn merged_conversation_is_searchable_by_number_and_contact_name() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "search", &vault);
    let client = unlocked(&cfg, &vault);
    client.capture_contact_book(&json!({
        "schema_version": 1,
        "book": {"id": "book", "owner_device_id": cfg.device_id.to_string(), "generation": "1", "state": "active", "region": "US"},
        "contacts": [{
            "id": "alice", "book_id": "book", "revision": "1", "display_name": "Alice Example",
            "name": {"given": "Alice", "family": "Example"},
            "phones": [{"id": "phone", "value": ADDRESS}], "emails": [], "addresses": [],
            "provenance": {"source_id": "alice-source", "read_only": false}
        }]
    }).to_string()).unwrap();
    client
        .resolve_contact_addresses_json(&json!({"addresses": [ADDRESS]}).to_string())
        .unwrap();
    let ids = [ConversationId::new(), ConversationId::new()];
    explicitly_captured(&client, ids[0], "first", "one");
    explicitly_captured(&client, ids[1], "second", "two");
    converge(&client);
    let survivor = ids
        .iter()
        .min_by_key(|id| id.to_string())
        .unwrap()
        .to_string();
    let conversations = client.list_conversations().unwrap();
    assert_eq!(conversations.len(), 1);
    assert_eq!(conversations[0].conversation_id.to_string(), survivor);
    for query in ["4155552671", "Alice"] {
        let hits = client
            .search_local(LocalSearchRequest {
                query: query.into(),
                kind: Some(SearchKind::Conversation),
                cursor: None,
                limit: Some(20),
            })
            .unwrap()
            .items;
        assert_eq!(hits.len(), 1, "query {query}");
        assert!(
            matches!(&hits[0], LocalSearchHit::Conversation { conversation_id, .. } if conversation_id == &survivor)
        );
    }
}

#[test]
fn pin_and_newer_folder_from_source_survive_merge() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "pin", &vault), &vault);
    let mut ids = [ConversationId::new(), ConversationId::new()];
    ids.sort_by_key(|id| id.to_string());
    explicitly_captured(&client, ids[0], "survivor", "one");
    explicitly_captured(&client, ids[1], "source", "two");
    client.set_conversation_pinned(ids[1], true).unwrap();
    client
        .set_conversation_folder(ids[0], ConversationFolder::Archived)
        .unwrap();
    client
        .set_conversation_folder(ids[1], ConversationFolder::Spam)
        .unwrap();
    converge(&client);
    let rows = client.list_conversations().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].conversation_id, ids[0]);
    assert!(rows[0].pinned);
    assert_eq!(rows[0].folder, ConversationFolder::Spam);
}

#[test]
fn opposite_event_order_converges_on_both_devices() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let first = unlocked(&config(&dir, "first-writer", &vault), &vault);
    let second = unlocked(&config(&dir, "second-writer", &vault), &vault);
    let left = unlocked(&config(&dir, "left", &vault), &vault);
    let right = unlocked(&config(&dir, "right", &vault), &vault);
    let ids = [ConversationId::new(), ConversationId::new()];
    let a = explicitly_captured(&first, ids[0], "first", "first");
    let b = explicitly_captured(&second, ids[1], "second", "second");
    let mut forward = Server::default();
    forward.upload(&first);
    forward.upload(&second);
    let reverse = Server {
        log: forward.log.iter().rev().cloned().collect(),
    };
    forward.sync(&left);
    reverse.sync(&right);
    converge(&left);
    converge(&right);
    let survivor = *ids.iter().min_by_key(|id| id.to_string()).unwrap();
    let expected = [a.message_id.to_string(), b.message_id.to_string()]
        .into_iter()
        .collect();
    for client in [&left, &right] {
        let rows = client.list_conversations().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].conversation_id, survivor);
        assert_eq!(message_ids(client, survivor), expected);
    }
}

#[test]
fn merged_source_accepts_quick_reply_and_new_source_message() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "reply", &vault);
    let client = unlocked(&cfg, &vault);
    let mut ids = [ConversationId::new(), ConversationId::new()];
    ids.sort_by_key(|id| id.to_string());
    let first = explicitly_captured(&client, ids[0], "survivor", "one");
    let source = explicitly_captured(&client, ids[1], "source", "two");
    converge(&client);
    let reply = client
        .queue_quick_reply(QuickReplyInput {
            command_id: CommandId::new(),
            conversation_id: ids[0],
            body: "reply to source".into(),
            route: route(&cfg),
            expected_transport: Transport::Sms,
            expected_member_revision: None,
        })
        .unwrap();
    let late = explicitly_captured(&client, ids[1], "old build", "three");
    assert_eq!(
        message_ids(&client, ids[0]),
        [
            first.message_id.to_string(),
            source.message_id.to_string(),
            reply.message_id.to_string(),
            late.message_id.to_string()
        ]
        .into_iter()
        .collect()
    );
}

#[test]
fn group_with_same_participant_is_not_merged() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "group", &vault), &vault);
    let direct = client
        .capture_incoming(incoming("direct", "direct"))
        .unwrap();
    let group = client
        .capture_incoming_mms(IncomingMms {
            conversation_id: Some(ConversationId::new()),
            sender_address: ADDRESS.into(),
            body: "group".into(),
            provider_message_id: Some("group".into()),
            imported: false,
            attachment_ids: vec![],
            recipients: vec!["+14155552672".into(), "+14155552673".into()],
            subject: None,
        })
        .unwrap();
    converge(&client);
    assert_ne!(direct.conversation_id, group.conversation_id);
    assert_eq!(client.list_conversations().unwrap().len(), 2);
    assert_eq!(
        client.conversation_redirect(group.conversation_id).unwrap(),
        None
    );
    assert_eq!(
        message_ids(&client, group.conversation_id),
        [group.message_id.to_string()].into_iter().collect()
    );
}

fn mapping_observation() -> RcsMappingObservation {
    let outgoing = NativeRcsOutgoing {
        outgoing_id: "google-outgoing".into(),
        sim_participant_id: "google-outgoing".into(),
        own_identity_raw: "+12025550100".into(),
        sim_payload: NativeRcsSimPayload {
            two: 2,
            sim_number: 7,
        },
        rcs_chats_enabled: true,
    };
    RcsMappingObservation {
        google_conversation_id: "google-conversation".into(),
        google_candidate_count: 1,
        participants: vec![RcsParticipantObservation {
            identity: ADDRESS.into(),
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
        outgoing: outgoing.clone(),
        native_evidence: NativeRcsEvidence {
            lifetime: NativeRcsLifetime {
                runtime_id: "runtime".into(),
                run_generation: 1,
                link_generation: 4,
                session_generation: 7,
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
            current_settings_sims: vec![outgoing],
            settings_validated_at_ms: 1_000,
            conversation_observed_at_ms: 1_000,
        },
        identity_region: "ZZ".into(),
        observed_at_ms: 1_000,
        link_generation: 4,
        session_generation: 7,
        context_revision: 1,
        canonicalizer_revision: 1,
        mapping_revision: 1,
        link_state: RcsLinkState::Linked,
    }
}

#[test]
fn rcs_mapped_conversation_is_not_merged() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "rcs", &vault), &vault);
    let mapped = client
        .capture_incoming(incoming("mapped", "mapped"))
        .unwrap();
    let outcome = client
        .verify_rcs_mapping(&mapping_observation(), 1_000)
        .unwrap();
    assert!(
        matches!(outcome, RcsMappingOutcome::Mapped(ref mapping) if mapping.conversation_id == mapped.conversation_id)
    );
    let other = explicitly_captured(&client, ConversationId::new(), "carrier", "carrier");
    converge(&client);
    assert_ne!(mapped.conversation_id, other.conversation_id);
    assert_eq!(client.list_conversations().unwrap().len(), 2);
    assert_eq!(
        client
            .conversation_redirect(mapped.conversation_id)
            .unwrap(),
        None
    );
    assert_eq!(
        client.conversation_redirect(other.conversation_id).unwrap(),
        None
    );
}

#[test]
fn synced_rcs_thread_absorbs_carrier_history_and_reconciles_send_again_and_mirror() {
    for carrier_is_lower in [true, false] {
        let dir = TempDir::new().unwrap();
        let vault = Vault::new();
        let desktop_config = config(&dir, "desktop", &vault);
        let gateway_config = config(&dir, "gateway", &vault);
        let other_config = config(&dir, "other", &vault);
        let desktop = unlocked(&desktop_config, &vault);
        let gateway = unlocked(&gateway_config, &vault);
        let other = unlocked(&other_config, &vault);
        let mut server = Server::default();
        let mut ids = [ConversationId::new(), ConversationId::new()];
        ids.sort_by_key(|id| id.to_string());
        let (carrier, rcs) = if carrier_is_lower {
            (ids[0], ids[1])
        } else {
            (ids[1], ids[0])
        };

        let rcs_history = explicitly_captured(&gateway, rcs, "rcs history", "rcs-history");
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
            .unwrap();
        let mut observation = mapping_observation();
        observation.identity_region = "US".into();
        assert!(matches!(
            gateway.verify_rcs_mapping(&observation, 1_000).unwrap(),
            RcsMappingOutcome::Mapped(ref mapping) if mapping.conversation_id == rcs
        ));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        gateway
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: gateway_config.device_id,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: now,
                    capability_revision: 2,
                    feature_bits: 1,
                    linked_since_ms: Some(now),
                },
                &[RcsEligibilityProjection {
                    conversation_id: rcs,
                    gateway_device_id: gateway_config.device_id,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 1,
                    observed_at_ms: now,
                }],
                now,
            )
            .unwrap();
        let carrier_history =
            explicitly_captured(&gateway, carrier, "carrier history", "carrier-history");
        let db = rusqlite::Connection::open(&gateway_config.database_path).unwrap();
        db.execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
        db.execute(
            "INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,recorded_at_ms) VALUES('old-capture',?1,'capture',?2,1)",
            rusqlite::params![carrier.to_string(), carrier_history.message_id.to_string()],
        ).unwrap();
        db.execute(
            "INSERT INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?1,'phone-install-a','android-subscription-7','thread-micha',?2)",
            rusqlite::params![gateway_config.device_id.to_string(), carrier.to_string()],
        ).unwrap();

        let owner = gateway.begin_rcs_link_ownership(rcs, 0).unwrap();
        for (id, mirror, direction, body) in [
            (
                "g-out-1",
                "MxOutMirror1234567890123",
                Direction::Outgoing,
                "Christmas letter",
            ),
            (
                "g-in-1",
                "MxInMirror1234567890123",
                Direction::Incoming,
                "reply",
            ),
        ] {
            let outcome = gateway
                .ingest_rcs_projected_record(
                    rcs,
                    owner.ownership_generation,
                    RcsProjectedRecord {
                        google_message_id: id.into(),
                        google_conversation_id: "google-conversation".into(),
                        direction,
                        body: body.into(),
                        sent_at_ms: Some(2_000),
                        tmp_id: None,
                        rcs_reported: true,
                        e2ee_reported: Some(true),
                        alternate_message_ids: vec![mirror.into()],
                        attachments: vec![],
                    },
                )
                .unwrap();
            assert!(
                matches!(
                    outcome,
                    RcsReceiveOutcome::Inserted | RcsReceiveOutcome::UnmatchedOutgoing
                ),
                "{outcome:?}"
            );
        }
        let projected_ids = message_ids(&gateway, rcs);

        server.upload(&gateway);
        server.sync(&desktop);
        let mut originals = Vec::new();
        for body in ["first failed send", "second failed send"] {
            let draft = desktop.create_compose_draft(Some(carrier)).unwrap();
            let draft = desktop
                .save_compose_draft(
                    draft.draft_id,
                    draft.revision,
                    ComposeDraftUpdate {
                        text: body.into(),
                        recipients: vec![ADDRESS.into()],
                        attachment_ids: vec![],
                        route: Some(route(&other_config)),
                        group_name: None,
                    },
                )
                .unwrap();
            originals.push(
                desktop
                    .send_compose_draft_with_options(
                        draft.draft_id,
                        draft.revision,
                        Default::default(),
                    )
                    .unwrap(),
            );
        }
        server.upload(&desktop);
        let records: Vec<_> = server
            .log
            .iter()
            .enumerate()
            .map(|(index, envelope)| SnapshotRecord {
                cursor: Cursor(index as u64 + 1),
                envelope: envelope.clone(),
            })
            .collect();
        let snapshot = other
            .begin_snapshot(
                Cursor(records.len() as u64),
                records.len() as u64,
                SnapshotPurpose::Resync,
            )
            .unwrap();
        other
            .append_snapshot_page(snapshot.generation, &records)
            .unwrap();
        other.finish_snapshot(snapshot.generation).unwrap();
        other.apply_pending(usize::MAX).unwrap();
        assert_eq!(other.retire_swallowed_commands().unwrap(), 2);
        server.upload(&other);
        server.sync(&desktop);
        let mut expected = projected_ids;
        expected.insert(carrier_history.message_id.to_string());
        expected.insert(rcs_history.message_id.to_string());
        for original in originals {
            assert_eq!(
                desktop
                    .message_by_id(original.message_id)
                    .unwrap()
                    .unwrap()
                    .send_state,
                Some(SendState::FailedBeforeSubmission)
            );
            expected.insert(original.message_id.to_string());
            let copy = desktop
                .send_again(original.message_id, route(&gateway_config))
                .unwrap();
            assert_eq!(copy.conversation_id, rcs);
            expected.insert(copy.message_id.to_string());
        }
        server.upload(&desktop);
        server.sync(&gateway);
        converge(&desktop);
        converge(&gateway);
        server.upload(&gateway);
        server.sync(&desktop);
        for client in [&desktop, &gateway] {
            let rows = client.list_conversations().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].conversation_id, rcs);
            assert_eq!(client.conversation_redirect(carrier).unwrap(), Some(rcs));
            assert_eq!(client.conversation_redirect(rcs).unwrap(), None);
            assert_eq!(message_ids(client, rcs), expected);
            assert!(!client.sync_work_status().unwrap().pending_apply);
        }
        let mapped: String = db.query_row("SELECT conversation_id FROM mms_thread_conversations WHERE provider_thread_id='thread-micha'", [], |row| row.get(0)).unwrap();
        assert_eq!(mapped, rcs.to_string());
        let mapped: String = db
            .query_row(
                "SELECT conversation_id FROM addresses WHERE address=?1",
                [ADDRESS],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(mapped, rcs.to_string());
        gateway
            .set_mms_own_address("android-subscription-7", "+12025550100")
            .unwrap();
        for (id, direction) in [
            ("MxOutMirror1234567890123", Direction::Outgoing),
            ("MxInMirror1234567890123", Direction::Incoming),
        ] {
            let acquisition = gateway
                .begin_mms_acquisition(MmsAcquisitionInput {
                    source: MmsSource {
                        source_generation: "phone-install-a".into(),
                        subscription_id: "android-subscription-7".into(),
                        provider_message_id: id.into(),
                        provider_thread_id: Some("thread-micha".into()),
                    },
                    direction,
                    sender_address: Some(
                        if direction == Direction::Outgoing {
                            "+12025550100"
                        } else {
                            ADDRESS
                        }
                        .into(),
                    ),
                    recipients: vec![
                        if direction == Direction::Outgoing {
                            ADDRESS
                        } else {
                            "+12025550100"
                        }
                        .into(),
                    ],
                    subject: None,
                    body: "mirror".into(),
                    imported: false,
                    observed_at_ms: 2_000,
                    provider_read: None,
                    transaction_id: Some(mirrored_transaction_id(id)),
                })
                .unwrap();
            assert_eq!(acquisition.conversation_id, rcs);
            assert!(
                gateway
                    .complete_mms_acquisition(&acquisition.acquisition_id)
                    .unwrap()
                    .duplicate
            );
            assert_eq!(message_ids(&gateway, rcs), expected);
        }
    }
}

#[test]
fn reapplying_same_message_after_merge_does_not_quarantine() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let producer = unlocked(&config(&dir, "producer", &vault), &vault);
    let receiver = unlocked(&config(&dir, "receiver", &vault), &vault);
    let mut ids = [ConversationId::new(), ConversationId::new()];
    ids.sort_by_key(|id| id.to_string());
    let original = explicitly_captured(&producer, ids[1], "replayed", "replayed");
    explicitly_captured(&receiver, ids[0], "survivor", "survivor");
    let mut server = Server::default();
    server.upload(&producer);
    let original_envelope = server.log[0].clone();
    assert_eq!(server.sync(&receiver).quarantined, 0);
    converge(&receiver);
    assert_eq!(
        receiver.conversation_redirect(ids[1]).unwrap(),
        Some(ids[0])
    );

    let root = derive_root_key(PASSPHRASE, &vault.profile).unwrap();
    let key = derive_purpose_key(&root, &vault.profile, KeyPurpose::Event).unwrap();
    let (nonce, ciphertext) = original_envelope.ciphertext.split_at(24);
    let encrypted = EncryptedEnvelope {
        nonce: nonce.try_into().unwrap(),
        ciphertext: ciphertext.to_vec(),
    };
    let plain = decrypt(&key, &original_envelope.aad_bytes().unwrap(), &encrypted).unwrap();
    let mut redelivery = original_envelope.clone();
    redelivery.envelope_id = EnvelopeId::new();
    redelivery.producer_sequence = SourceSequence(original_envelope.producer_sequence.0 + 1);
    let encrypted = encrypt(&key, &redelivery.aad_bytes().unwrap(), &plain).unwrap();
    redelivery.ciphertext = [encrypted.nonce.as_slice(), &encrypted.ciphertext].concat();
    receiver.ingest(&redelivery, Cursor(2)).unwrap();
    let report = receiver.apply_pending(100).unwrap();
    assert_eq!(report.quarantined, 0);
    assert_eq!(report.applied, 1);
    assert!(message_ids(&receiver, ids[0]).contains(&original.message_id.to_string()));
    assert_eq!(message_ids(&receiver, ids[0]).len(), 2);
}

// --- RCS group + carrier MMS group convergence, suppression, unmerge, and own-number safety ---

const SAM: &str = "+14155552672";
const LEE: &str = "+14155552673";
const SELF: &str = "+14155550100";
const GOOGLE_GROUP: &str = "g-split-group";

fn split_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn split_sqlcipher(path: &std::path::Path) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(path).unwrap();
    connection
        .execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
    connection
}

fn split_participant(number: &str, is_self: bool) -> serde_json::Value {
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

fn split_group(others: &[&str], last_message_ms: i64) -> serde_json::Value {
    let mut participants = vec![split_participant(SELF, true)];
    participants.extend(others.iter().map(|number| split_participant(number, false)));
    json!({
        "google_conversation_id": GOOGLE_GROUP,
        "conversation_type": 2,
        "conversation_status": 1,
        "classification": "eligible",
        "group": true,
        "visible_non_self_count": others.len(),
        "last_message_ms": last_message_ms,
        "participants": participants,
        "name": "Split",
        "is_group_chat": true,
        "read_only": false,
        "invisible_participant_count": 0,
        "member_digest": format!("digest-{}", others.len()),
    })
}

fn split_snapshot(revision: u64, conversations: Vec<serde_json::Value>) -> String {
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

/// A linked gateway (its RCS link is live and its SIM's own number is `SELF`).
fn linked_split_gateway(directory: &tempfile::TempDir, vault: &Vault) -> (Client, ClientConfig) {
    let config = config(directory, "split-rcs-group", vault);
    let client = unlocked(&config, vault);
    let now = split_now_ms();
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
    client
        .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, now, now)
        .unwrap();
    split_sqlcipher(&config.database_path)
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
    client.set_mms_own_address("sim", SELF).unwrap();
    (client, config)
}

/// Adopts Google's candidate snapshot `revision` for the group and returns its RCS receive context.
fn adopt_split_group(
    client: &Client,
    revision: u64,
    conversations: Vec<serde_json::Value>,
) -> RcsReceiveContext {
    client
        .ingest_group_candidates(&split_snapshot(revision, conversations), split_now_ms())
        .unwrap();
    client.rcs_receive_context(GOOGLE_GROUP).unwrap().unwrap()
}

fn rcs_incoming(google_message_id: &str, body: &str, sent_at_ms: i64) -> RcsProjectedRecord {
    RcsProjectedRecord {
        google_message_id: google_message_id.into(),
        google_conversation_id: GOOGLE_GROUP.into(),
        direction: Direction::Incoming,
        body: body.into(),
        sent_at_ms: Some(sent_at_ms),
        tmp_id: None,
        rcs_reported: true,
        e2ee_reported: None,
        alternate_message_ids: Vec::new(),
        attachments: Vec::new(),
    }
}

/// A carrier-only group MMS from `ADDRESS` to `SAM` and `SELF` on subscription `subscription`.
fn group_mms_on(
    subscription: &str,
    provider_id: &str,
    thread: &str,
    body: &str,
    observed_at_ms: i64,
    subject: Option<&str>,
) -> MmsAcquisitionInput {
    MmsAcquisitionInput {
        source: MmsSource {
            source_generation: "carrier-install".into(),
            subscription_id: subscription.into(),
            provider_message_id: provider_id.into(),
            provider_thread_id: Some(thread.into()),
        },
        direction: Direction::Incoming,
        sender_address: Some(ADDRESS.into()),
        recipients: vec![SAM.into(), SELF.into()],
        subject: subject.map(Into::into),
        body: body.into(),
        imported: false,
        observed_at_ms,
        provider_read: None,
        transaction_id: None,
    }
}

fn carrier_group_mms(
    provider_id: &str,
    thread: &str,
    body: &str,
    observed_at_ms: i64,
    subject: Option<&str>,
) -> MmsAcquisitionInput {
    group_mms_on("sim", provider_id, thread, body, observed_at_ms, subject)
}

fn capture_mms(client: &Client, input: MmsAcquisitionInput) -> Captured {
    let acquisition = client.begin_mms_acquisition(input).unwrap();
    client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap()
}

fn seen_flag(config: &ClientConfig, message: MessageId) -> i64 {
    split_sqlcipher(&config.database_path)
        .query_row(
            "SELECT seen FROM messages WHERE id=?",
            [message.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

/// Distinct conversations that the provider thread's mapping rows point at.
fn thread_conversations(config: &ClientConfig, provider_thread_id: &str) -> Vec<String> {
    split_sqlcipher(&config.database_path)
        .prepare("SELECT DISTINCT conversation_id FROM mms_thread_conversations WHERE provider_thread_id=? ORDER BY conversation_id")
        .unwrap()
        .query_map([provider_thread_id], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn rows_pointing_at(config: &ClientConfig, conversation: ConversationId) -> i64 {
    split_sqlcipher(&config.database_path)
        .query_row(
            "SELECT COUNT(*) FROM mms_thread_conversations WHERE conversation_id=?",
            [conversation.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

/// Shared arrangement: an RCS group `[ALEX, SAM]` on the gateway, and a carrier group captured on
/// a phone then synced in. `twin` is the cross-conversation duplicate of the canonical RCS `hello`.
struct SplitGroup {
    _directory: tempfile::TempDir,
    client: Client,
    config: ClientConfig,
    rcs: ConversationId,
    canonical: MessageId,
    twin: Captured,
    unmatched: Option<Captured>,
}

fn split_group_converged_with(include_unmatched: bool) -> SplitGroup {
    // The carrier history is captured on a phone that knows no RCS group, then synced into the
    // gateway. Adopting the group first and capturing on the gateway would bind the carrier
    // history straight into the group's conversation, leaving no separate carrier conversation.
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let (client, config) = linked_split_gateway(&directory, &vault);
    let now = split_now_ms();
    let context = adopt_split_group(&client, 1, vec![split_group(&[ADDRESS, SAM], now)]);
    let phone = unlocked(&self::config(&directory, "split-phone", &vault), &vault);
    phone.set_mms_own_address("sim", SELF).unwrap();
    let twin = capture_mms(
        &phone,
        carrier_group_mms("twin", "carrier-thread", "hello", now, None),
    );
    let unmatched = include_unmatched.then(|| {
        capture_mms(
            &phone,
            carrier_group_mms(
                "unmatched",
                "carrier-thread",
                "carrier only",
                now + 1_000,
                Some("subject"),
            ),
        )
    });
    // Inserted before the sync: adopting the group and syncing the carrier history merges the
    // carrier conversation into the RCS group during apply, which moves rows recorded so far.
    split_sqlcipher(&config.database_path)
        .execute(
            "INSERT INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?,'carrier-install','sim','carrier-thread',?)",
            rusqlite::params![config.device_id.to_string(), twin.conversation_id.to_string()],
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&phone);
    server.sync(&client);
    let outcome = client
        .ingest_rcs_receive_observation(
            context.conversation_id,
            context.ownership_generation,
            rcs_incoming("rcs-hello", "hello", now),
            Some(RcsGroupSender::Address(ADDRESS.into())),
            RcsObservationProvenance::Live,
        )
        .unwrap();
    assert_eq!(outcome, RcsReceiveOutcome::Inserted);
    converge(&client);
    let canonical = client
        .messages(context.conversation_id)
        .unwrap()
        .into_iter()
        .find(|message| message.payload.body == "hello")
        .unwrap()
        .payload
        .record
        .message_id;
    SplitGroup {
        _directory: directory,
        client,
        config,
        rcs: context.conversation_id,
        canonical,
        twin,
        unmatched,
    }
}

fn split_group_converged() -> SplitGroup {
    split_group_converged_with(true)
}

#[test]
fn split_rcs_and_carrier_group_converge_and_suppress_cross_conversation_twin() {
    let fixture = split_group_converged();
    let client = &fixture.client;
    let rcs = fixture.rcs;
    let twin = fixture.twin.message_id;
    let carrier = fixture.twin.conversation_id;
    let unmatched = fixture.unmatched.as_ref().unwrap();
    assert_ne!(carrier, rcs);
    assert_eq!(client.conversation_redirect(carrier).unwrap(), Some(rcs));
    assert_eq!(client.list_conversations().unwrap().len(), 1);
    assert_eq!(
        message_ids(client, rcs),
        [
            fixture.canonical.to_string(),
            unmatched.message_id.to_string()
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(client.unread_count(rcs).unwrap(), 2);
    assert_eq!(client.list_conversations().unwrap()[0].unread_count, 2);

    let batched: BTreeSet<String> = client
        .unread_message_batches()
        .unwrap()
        .into_iter()
        .flatten()
        .map(|id| id.to_string())
        .collect();
    assert!(!batched.contains(&twin.to_string()));
    assert!(batched.contains(&fixture.canonical.to_string()));

    assert_eq!(client.mark_read_batch(&[twin]).unwrap(), 0);
    assert!(matches!(
        client.mark_seen_batch(&[twin]),
        Err(Error::NotFound)
    ));

    let hits = client
        .search_local(LocalSearchRequest {
            query: "hello".into(),
            kind: Some(SearchKind::Message),
            cursor: None,
            limit: Some(20),
        })
        .unwrap()
        .items;
    assert!(hits.iter().all(|hit| !matches!(
        hit,
        LocalSearchHit::Message { message_id, .. } if *message_id == twin.to_string()
    )));

    let window = client
        .load_message_window(MessageWindowRequest::Around {
            conversation_id: rcs.to_string(),
            message_id: fixture.canonical.to_string(),
        })
        .unwrap();
    assert!(
        window
            .messages
            .iter()
            .all(|m| m.payload.record.message_id != twin)
    );

    assert_eq!(
        thread_conversations(&fixture.config, "carrier-thread"),
        vec![rcs.to_string()],
        "carrier={carrier} rcs={rcs}"
    );
    assert_eq!(rows_pointing_at(&fixture.config, carrier), 0);
    let leaked: i64 = split_sqlcipher(&fixture.config.database_path)
        .query_row(
            "SELECT COUNT(*) FROM addresses WHERE conversation_id=?",
            [carrier.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0);
}

#[test]
fn canonical_read_marks_suppressed_twin_seen_locally_without_read_state_rows() {
    let fixture = split_group_converged();
    let client = &fixture.client;
    let twin = fixture.twin.message_id;
    let mut settings = client.gateway_settings().unwrap();
    settings.phone_read_enabled = true;
    client.set_gateway_settings(settings).unwrap();
    let outbox_before = client.pending_outbox().unwrap().len();
    assert!(client.mark_seen(fixture.canonical).unwrap());
    assert_eq!(client.pending_outbox().unwrap().len(), outbox_before + 1);
    assert_eq!(seen_flag(&fixture.config, twin), 1);
    let seen_rows: i64 = split_sqlcipher(&fixture.config.database_path)
        .query_row(
            "SELECT COUNT(*) FROM seen_messages WHERE id=?",
            [twin.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(seen_rows, 0);
    assert_eq!(client.unread_count(fixture.rcs).unwrap(), 1);
}

#[test]
fn suppressed_mms_twin_does_not_block_rcs_read_receipt_attempt() {
    let fixture = split_group_converged_with(false);
    let client = &fixture.client;
    let mut settings = client.gateway_settings().unwrap();
    settings.phone_read_enabled = true;
    client.set_gateway_settings(settings).unwrap();
    let now = split_now_ms();
    assert!(client.mark_seen(fixture.canonical).unwrap());
    assert!(
        client
            .pending_rcs_read_effects(now, 16)
            .unwrap()
            .iter()
            .any(|effect| effect.google_conversation_id == GOOGLE_GROUP)
    );
    let decision = client.begin_rcs_read_attempt(GOOGLE_GROUP, now).unwrap();
    let RcsReadAttemptDecision::Permit {
        accepted_latest_ids,
        attempt_token,
        ..
    } = decision
    else {
        panic!("permit, got {decision:?}")
    };
    assert_eq!(accepted_latest_ids, vec!["rcs-hello".to_owned()]);
    client
        .finish_rcs_read_attempt(GOOGLE_GROUP, attempt_token, RcsReadOutcome::Marked)
        .unwrap();
}

#[test]
fn unmerge_restores_carrier_group_thread_and_unsuppresses_twin() {
    let fixture = split_group_converged();
    let client = &fixture.client;
    let rcs = fixture.rcs;
    let twin = fixture.twin.message_id;
    let carrier = fixture.twin.conversation_id;
    let now = split_now_ms();
    // A thread native to the RCS group: a roster change retires it, while the moved carrier
    // thread survives and is restored to `carrier`.
    split_sqlcipher(&fixture.config.database_path)
        .execute(
            "INSERT INTO mms_thread_conversations(source_device_id,source_generation,subscription_id,provider_thread_id,conversation_id) VALUES(?,'carrier-install','sim','target-native-thread',?)",
            rusqlite::params![fixture.config.device_id.to_string(), rcs.to_string()],
        )
        .unwrap();
    adopt_split_group(client, 2, vec![split_group(&[ADDRESS, SAM, LEE], now)]);
    converge(client);
    assert_eq!(client.conversation_redirect(carrier).unwrap(), None);
    assert_eq!(client.list_conversations().unwrap().len(), 2);
    assert!(thread_conversations(&fixture.config, "carrier-thread").contains(&carrier.to_string()));
    let target_native: i64 = split_sqlcipher(&fixture.config.database_path)
        .query_row(
            "SELECT COUNT(*) FROM mms_thread_conversations WHERE provider_thread_id='target-native-thread'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(target_native, 0);
    assert_eq!(rows_pointing_at(&fixture.config, rcs), 0);
    assert!(message_ids(client, carrier).contains(&twin.to_string()));
    assert_eq!(client.unread_count(carrier).unwrap(), 2);
    assert_ne!(carrier, rcs);
}

#[test]
fn post_merge_carrier_capture_on_moved_thread_projects_to_rcs_and_splits_back_to_carrier() {
    let fixture = split_group_converged();
    let client = &fixture.client;
    let twin = fixture.twin.message_id.to_string();
    let carrier = fixture.twin.conversation_id;
    let rcs = fixture.rcs;
    let now = split_now_ms();
    let post_merge = capture_mms(
        client,
        carrier_group_mms(
            "post-merge",
            "carrier-thread",
            "while merged",
            now + 2_000,
            None,
        ),
    );
    let post_merge_id = post_merge.message_id.to_string();
    assert!(message_ids(client, rcs).contains(&post_merge_id));
    adopt_split_group(client, 2, vec![split_group(&[ADDRESS, SAM, LEE], now)]);
    converge(client);
    assert_eq!(client.conversation_redirect(carrier).unwrap(), None);
    assert!(message_ids(client, carrier).contains(&post_merge_id));
    assert!(message_ids(client, carrier).contains(&twin));
    assert!(!message_ids(client, rcs).contains(&post_merge_id));
    assert!(!message_ids(client, rcs).contains(&twin));
    assert!(thread_conversations(&fixture.config, "carrier-thread").contains(&carrier.to_string()));
}

#[test]
fn withdrawn_rcs_group_keeps_carrier_merge() {
    let fixture = split_group_converged();
    let client = &fixture.client;
    let carrier = fixture.twin.conversation_id;
    let now = split_now_ms();
    let mut withdrawn = split_group(&[ADDRESS, SAM], now);
    withdrawn["read_only"] = json!(true);
    client
        .ingest_group_candidates(&split_snapshot(2, vec![withdrawn]), now)
        .unwrap();
    converge(client);
    assert_eq!(
        client.conversation_redirect(carrier).unwrap(),
        Some(fixture.rcs)
    );
}

#[test]
fn other_vault_own_number_in_carrier_group_blocks_auto_merge() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let (gateway, _gateway_config) = linked_split_gateway(&directory, &vault);
    let now = split_now_ms();
    // The RCS group and the carrier group have identical rosters, `[ADDRESS, SAM]` once the
    // capturing SIM's own number is stripped. SAM is another vault phone's own address, which
    // alone must keep the carrier group from merging into the RCS group.
    let context = adopt_split_group(&gateway, 1, vec![split_group(&[ADDRESS, SAM], now)]);
    assert_eq!(
        gateway
            .ingest_rcs_receive_observation(
                context.conversation_id,
                context.ownership_generation,
                rcs_incoming("vault-rcs", "rcs hello", now),
                Some(RcsGroupSender::Address(ADDRESS.into())),
                RcsObservationProvenance::Live,
            )
            .unwrap(),
        RcsReceiveOutcome::Inserted
    );
    let phone_a = unlocked(&config(&directory, "vault-phone-a", &vault), &vault);
    phone_a.set_mms_own_address("sim", SELF).unwrap();
    let phone_b = unlocked(&config(&directory, "vault-phone-b", &vault), &vault);
    phone_b.set_mms_own_address("sim-b", SAM).unwrap();
    let carrier = capture_mms(
        &phone_a,
        carrier_group_mms("vault-a", "vault-thread-a", "one", now, None),
    )
    .conversation_id;
    let mut server = Server::default();
    server.upload(&phone_a);
    server.upload(&phone_b);
    server.sync(&gateway);
    converge(&gateway);
    assert_eq!(gateway.conversation_redirect(carrier).unwrap(), None);
    assert_eq!(gateway.list_conversations().unwrap().len(), 2);
}

#[test]
fn merged_carrier_group_send_obeys_surviving_rcs_group_authority() {
    // (a) The surviving RCS group is withdrawn: the merged-away carrier send is refused.
    {
        let directory = tempfile::TempDir::new().unwrap();
        let vault = Vault::new();
        let (gateway, gateway_config) = linked_split_gateway(&directory, &vault);
        let now = split_now_ms();
        let rcs =
            adopt_split_group(&gateway, 1, vec![split_group(&[ADDRESS, SAM], now)]).conversation_id;
        let phone = unlocked(&config(&directory, "send-phone", &vault), &vault);
        phone.set_mms_own_address("sim", SELF).unwrap();
        let captured = capture_mms(
            &phone,
            carrier_group_mms("send-a", "send-thread-a", "seed", now, None),
        );
        let carrier = captured.conversation_id;
        let queued = phone
            .queue_mms(
                OutgoingMms {
                    conversation_id: carrier,
                    recipients: vec![ADDRESS.into(), SAM.into()],
                    body: "queued".into(),
                    attachment_ids: vec![],
                    subject: None,
                },
                route(&gateway_config),
            )
            .unwrap();
        let mut server = Server::default();
        server.upload(&phone);
        server.sync(&gateway);
        gateway.apply_pending(usize::MAX).unwrap();
        converge(&gateway);
        assert_eq!(gateway.conversation_redirect(carrier).unwrap(), Some(rcs));
        let mut withdrawn = split_group(&[ADDRESS, SAM], now);
        withdrawn["read_only"] = json!(true);
        gateway
            .ingest_group_candidates(&split_snapshot(2, vec![withdrawn]), now)
            .unwrap();
        converge(&gateway);
        assert_eq!(
            gateway
                .begin_send_attempt_at(queued.command_id, split_now_ms())
                .unwrap(),
            PermitDecision::Blocked(PermitBlock::GroupRefused(SendRefusalReason::Withdrawn))
        );
        assert_eq!(
            gateway.group_send_reason(queued.command_id).unwrap(),
            Some(SendRefusalReason::Withdrawn)
        );
    }
    // (b) The surviving RCS link is held by another gateway: a second gateway refuses the send.
    {
        let directory = tempfile::TempDir::new().unwrap();
        let vault = Vault::new();
        let (gateway, _gateway_config) = linked_split_gateway(&directory, &vault);
        let now = split_now_ms();
        let rcs =
            adopt_split_group(&gateway, 1, vec![split_group(&[ADDRESS, SAM], now)]).conversation_id;
        let other_config = config(&directory, "other-gateway", &vault);
        let other = unlocked(&other_config, &vault);
        let phone = unlocked(&config(&directory, "send-phone-b", &vault), &vault);
        phone.set_mms_own_address("sim", SELF).unwrap();
        let captured = capture_mms(
            &phone,
            carrier_group_mms("send-b", "send-thread-b", "seed", now, None),
        );
        let carrier = captured.conversation_id;
        let queued = phone
            .queue_mms(
                OutgoingMms {
                    conversation_id: carrier,
                    recipients: vec![ADDRESS.into(), SAM.into()],
                    body: "queued".into(),
                    attachment_ids: vec![],
                    subject: None,
                },
                route(&other_config),
            )
            .unwrap();
        let mut server = Server::default();
        server.upload(&gateway);
        server.upload(&phone);
        server.sync(&other);
        other.apply_pending(usize::MAX).unwrap();
        converge(&other);
        assert_eq!(other.conversation_redirect(carrier).unwrap(), Some(rcs));
        assert_eq!(
            other
                .begin_send_attempt_at(queued.command_id, split_now_ms())
                .unwrap(),
            PermitDecision::Blocked(PermitBlock::CarrierOnlyProofUnavailable)
        );
    }
}

/// Delivers `server.log[..end]` to `client`, advancing its receive cursor the way `Server::sync`
/// does, so a test can hold back the envelopes after `end`.
fn deliver_until(server: &Server, client: &Client, end: usize) {
    let from = usize::try_from(client.receive_cursor().unwrap().0).unwrap();
    for (index, envelope) in server.log.iter().enumerate().take(end).skip(from) {
        let result = client.ingest(envelope, Cursor(index as u64 + 1)).unwrap();
        assert!(matches!(
            result,
            IngestResult::Journaled | IngestResult::Duplicate
        ));
    }
    assert_eq!(client.receive_cursor().unwrap().0, end as u64);
    client.observe_replay_head(Cursor(end as u64)).unwrap();
    client.apply_pending(100).unwrap();
}

/// Banner candidates the client would show now.
fn banner_ids(client: &Client) -> BTreeSet<String> {
    client
        .pending_banner_candidates(10)
        .unwrap()
        .into_iter()
        .map(|candidate| candidate.id)
        .collect()
}

/// Ingests the RCS media caption `"same caption"` (one JPEG attachment) into the group of `context`.
fn ingest_media_caption(gateway: &Client, context: &RcsReceiveContext, sent_at_ms: i64) {
    let mut caption = rcs_incoming("rcs-media-cap", "same caption", sent_at_ms);
    caption.attachments = vec![RcsIncomingAttachment {
        original_index: 0,
        media_type: "image/jpeg".into(),
        display_name: "photo.jpg".into(),
        plaintext_bytes: 1_024,
        too_large: false,
        media_ref: "google-media-ref".into(),
    }];
    assert_eq!(
        gateway
            .ingest_rcs_receive_observation(
                context.conversation_id,
                context.ownership_generation,
                caption,
                Some(RcsGroupSender::Address(ADDRESS.into())),
                RcsObservationProvenance::Historical,
            )
            .unwrap(),
        RcsReceiveOutcome::Inserted
    );
}

/// Uploads `gateway`'s outbox, then moves the envelope whose plaintext contains `caption` to the
/// front of the upload, so a batch ending right after it holds the caption and no media state.
/// Returns that envelope's index in the log.
fn upload_caption_first(
    server: &mut Server,
    gateway: &Client,
    vault: &Vault,
    caption: &str,
) -> usize {
    let caption_index = server.log.len();
    server.upload(gateway);
    assert!(server.log.len() >= caption_index + 2);
    let root = derive_root_key(PASSPHRASE, &vault.profile).unwrap();
    let event_key = derive_purpose_key(&root, &vault.profile, KeyPurpose::Event).unwrap();
    let caption_offset = server.log[caption_index..]
        .iter()
        .position(|envelope| {
            let (nonce, ciphertext) = envelope.ciphertext.split_at(24);
            let encrypted = EncryptedEnvelope {
                nonce: nonce.try_into().unwrap(),
                ciphertext: ciphertext.to_vec(),
            };
            let plain = decrypt(&event_key, &envelope.aad_bytes().unwrap(), &encrypted).unwrap();
            String::from_utf8_lossy(&plain).contains(caption)
        })
        .unwrap();
    if caption_offset != 0 {
        server
            .log
            .swap(caption_index, caption_index + caption_offset);
    }
    caption_index
}

#[test]
fn replica_late_media_checkpoint_restores_visibility_unread_and_banner() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let (gateway, _gateway_config) = linked_split_gateway(&directory, &vault);
    let now = split_now_ms();
    let context = adopt_split_group(&gateway, 1, vec![split_group(&[ADDRESS, SAM], now)]);
    let rcs = context.conversation_id;
    let phone = unlocked(&config(&directory, "late-media-phone", &vault), &vault);
    phone.set_mms_own_address("sim", SELF).unwrap();
    let carrier_mms = capture_mms(
        &phone,
        carrier_group_mms("late-carrier", "late-thread", "same caption", now, None),
    );
    let mms_id = carrier_mms.message_id.to_string();
    let replica_config = config(&directory, "late-media-replica", &vault);
    let replica = unlocked(&replica_config, &vault);
    let mut server = Server::default();
    server.upload(&phone);
    server.upload(&gateway);
    server.sync(&replica);
    converge(&replica);
    assert_eq!(
        replica
            .conversation_redirect(carrier_mms.conversation_id)
            .unwrap(),
        Some(rcs)
    );
    assert!(message_ids(&replica, rcs).contains(&mms_id));
    assert!(banner_ids(&replica).contains(&mms_id));
    assert_eq!(replica.unread_count(rcs).unwrap(), 1);

    // The caption arrives with media. Its Message envelope is queued before the media checkpoint.
    ingest_media_caption(&gateway, &context, now);
    let caption_index = upload_caption_first(&mut server, &gateway, &vault, "same caption");

    // Batch 1: only the caption Message. Its text-only view suppresses the carrier twin.
    deliver_until(&server, &replica, caption_index + 1);
    converge(&replica);
    assert!(!message_ids(&replica, rcs).contains(&mms_id));
    assert!(!banner_ids(&replica).contains(&mms_id));
    assert_eq!(seen_flag(&replica_config, carrier_mms.message_id), 1);

    // Batch 2: the media checkpoint binds the media, so the caption no longer suppresses the twin.
    deliver_until(&server, &replica, server.log.len());
    converge(&replica);
    assert!(message_ids(&replica, rcs).contains(&mms_id));
    assert_eq!(replica.unread_count(rcs).unwrap(), 1);
    assert_eq!(seen_flag(&replica_config, carrier_mms.message_id), 0);
    assert!(banner_ids(&replica).contains(&mms_id));
}

#[test]
fn replica_late_media_caption_first_still_restores_banner_and_unread() {
    let directory = tempfile::TempDir::new().unwrap();
    let vault = Vault::new();
    let (gateway, _gateway_config) = linked_split_gateway(&directory, &vault);
    let now = split_now_ms();
    let context = adopt_split_group(&gateway, 1, vec![split_group(&[ADDRESS, SAM], now)]);
    let rcs = context.conversation_id;
    let phone = unlocked(&config(&directory, "caption-first-phone", &vault), &vault);
    phone.set_mms_own_address("sim", SELF).unwrap();
    let replica_config = config(&directory, "caption-first-replica", &vault);
    let replica = unlocked(&replica_config, &vault);
    let mut server = Server::default();
    server.upload(&gateway);
    server.sync(&replica);
    converge(&replica);

    // The caption is delivered first, text-only, so the replica holds it as seen.
    ingest_media_caption(&gateway, &context, now);
    let caption_index = upload_caption_first(&mut server, &gateway, &vault, "same caption");
    let media_start = caption_index + 1;
    deliver_until(&server, &replica, media_start);
    converge(&replica);

    // The live carrier copy arrives after the caption. Its phone upload is ordered before the
    // media checkpoint, so Batch 1 holds the phone's messages and not the checkpoint.
    let carrier_mms = capture_mms(
        &phone,
        carrier_group_mms(
            "caption-first-carrier",
            "caption-first-thread",
            "same caption",
            split_now_ms(),
            None,
        ),
    );
    let mms_id = carrier_mms.message_id.to_string();
    let phone_start = server.log.len();
    let phone_count = server.upload(&phone);
    server.log[media_start..].rotate_left(phone_start - media_start);

    // Batch 1: the caption suppresses the carrier copy before the media checkpoint binds the media.
    deliver_until(&server, &replica, media_start + phone_count);
    converge(&replica);
    assert_eq!(
        replica
            .conversation_redirect(carrier_mms.conversation_id)
            .unwrap(),
        Some(rcs)
    );
    assert!(!message_ids(&replica, rcs).contains(&mms_id));
    assert!(!banner_ids(&replica).contains(&mms_id));
    assert_eq!(seen_flag(&replica_config, carrier_mms.message_id), 1);

    // Batch 2: the checkpoint restores visibility, unread state, and the banner.
    deliver_until(&server, &replica, server.log.len());
    converge(&replica);
    assert!(message_ids(&replica, rcs).contains(&mms_id));
    assert_eq!(replica.unread_count(rcs).unwrap(), 1);
    assert_eq!(seen_flag(&replica_config, carrier_mms.message_id), 0);
    assert!(banner_ids(&replica).contains(&mms_id));
}
