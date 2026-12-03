//! Durable, local-only provider acquisition before an immutable MMS event is published.
use crate::common::*;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

fn enable_phone_read(client: &Client) {
    let mut settings = client.gateway_settings().unwrap();
    settings.phone_read_enabled = true;
    client.set_gateway_settings(settings).unwrap();
}

fn input(id: &str, direction: Direction) -> MmsAcquisitionInput {
    MmsAcquisitionInput {
        source: MmsSource {
            source_generation: "phone-install-a".into(),
            subscription_id: "sim-1".into(),
            provider_message_id: id.into(),
            provider_thread_id: Some("thread-7".into()),
        },
        direction,
        sender_address: if direction == Direction::Incoming {
            Some(ADDRESS.into())
        } else {
            None
        },
        recipients: if direction == Direction::Outgoing {
            vec![ADDRESS.into()]
        } else {
            Vec::new()
        },
        subject: Some("subject".into()),
        body: "hello".into(),
        imported: false,
        observed_at_ms: 1,
        provider_read: None,
        transaction_id: None,
    }
}

#[test]
fn transaction_id_bound_accepts_group_and_limit_but_rejects_over_limit() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let group = mirrored_group_transaction_id(&"a".repeat(36));
    assert_eq!(group.len(), 382);
    for (index, transaction_id, expected) in [
        (0, group, MmsAcquisitionState::Pending),
        (1, "a".repeat(1024), MmsAcquisitionState::Pending),
        (2, "a".repeat(1025), MmsAcquisitionState::Unavailable),
    ] {
        let mut row = input(&index.to_string(), Direction::Incoming);
        row.transaction_id = Some(transaction_id);
        let acquisition = client.begin_mms_acquisition(row).unwrap();
        assert_eq!(acquisition.state, expected);
        if expected == MmsAcquisitionState::Unavailable {
            assert_eq!(
                acquisition.reason.as_deref(),
                Some("provider metadata unavailable")
            );
        }
    }
}

#[test]
fn excessive_group_recipient_count_remains_unavailable() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let mut row = input("row", Direction::Incoming);
    row.recipients = vec![ADDRESS.into(); 21];
    let acquisition = client.begin_mms_acquisition(row).unwrap();
    assert_eq!(acquisition.state, MmsAcquisitionState::Unavailable);
    assert_eq!(
        acquisition.reason.as_deref(),
        Some("provider metadata unavailable")
    );
}

fn attachment(client: &Client, dir: &TempDir, name: &str) -> AttachmentId {
    let path = dir.path().join(name);
    fs::write(&path, b"MMS bytes").unwrap();
    client
        .prepare_attachment(&path, "image/png", name)
        .unwrap()
        .attachment_id
}

#[test]
fn acquisition_parts_complete_once_and_survives_reopen() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "gateway", &vault);
    let client = unlocked(&cfg, &vault);
    let acquisition = client
        .begin_mms_acquisition(input("100", Direction::Incoming))
        .unwrap();
    let part = attachment(&client, &dir, "one.png");
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "part-1", part)
        .unwrap();
    let stored_parts = client
        .mms_acquisition_parts(&acquisition.acquisition_id)
        .unwrap();
    assert_eq!(stored_parts.len(), 1);
    assert_eq!(stored_parts[0].provider_part_id, "part-1");
    assert_eq!(stored_parts[0].attachment_id, part);
    assert_eq!(client.mms_pending_media_bytes().unwrap(), 9);
    let completed = client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    assert!(!completed.duplicate);
    assert_eq!(
        client
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap(),
        Captured {
            duplicate: true,
            ..completed.clone()
        }
    );
    assert!(client.mms_acquisitions(10).unwrap().is_empty());
    assert_eq!(
        client
            .mms_acquisition_parts(&acquisition.acquisition_id)
            .unwrap()[0]
            .attachment_id,
        part
    );
    drop(client);
    let reopened = unlocked(&cfg, &vault);
    assert_eq!(
        reopened
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap(),
        Captured {
            duplicate: true,
            ..completed
        }
    );
}

#[test]
fn part_mapping_reopens_before_complete_and_is_idempotent_after_complete() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "gateway", &vault);
    let client = unlocked(&cfg, &vault);
    let acquisition = client
        .begin_mms_acquisition(input("reopen", Direction::Incoming))
        .unwrap();
    let part = attachment(&client, &dir, "reopen.png");
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "1", part)
        .unwrap();
    drop(client);
    let client = unlocked(&cfg, &vault);
    assert_eq!(
        client
            .mms_acquisition_parts(&acquisition.acquisition_id)
            .unwrap()[0]
            .attachment_id,
        part
    );
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "1", part)
        .unwrap();
    client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "1", part)
        .unwrap();
}

#[test]
fn mapped_parts_preserve_order_when_retried_as_an_ordered_prefix() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let acquisition = client
        .begin_mms_acquisition(input("parts", Direction::Incoming))
        .unwrap();
    let first = attachment(&client, &dir, "first.png");
    let second = attachment(&client, &dir, "second.png");
    // A failed copy of part 2 prevents mapping it; retry part 2 before any later part.
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "1", first)
        .unwrap();
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "2", second)
        .unwrap();
    assert_eq!(
        client
            .mms_acquisition_parts(&acquisition.acquisition_id)
            .unwrap()
            .iter()
            .map(|part| part.provider_part_id.as_str())
            .collect::<Vec<_>>(),
        vec!["1", "2"]
    );
}

#[test]
fn terminal_acquisitions_reject_new_part_mappings_without_consuming_quota() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let blocked = client
        .begin_mms_acquisition(input("blocked-late-part", Direction::Incoming))
        .unwrap();
    let unavailable = client
        .begin_mms_acquisition(input("unavailable-late-part", Direction::Incoming))
        .unwrap();
    client
        .set_mms_acquisition_state(
            &blocked.acquisition_id,
            MmsAcquisitionState::Blocked,
            Some("policy"),
        )
        .unwrap();
    client
        .set_mms_acquisition_state(
            &unavailable.acquisition_id,
            MmsAcquisitionState::Unavailable,
            Some("provider missing"),
        )
        .unwrap();
    let before_quota = client.mms_pending_media_bytes().unwrap();
    let part = attachment(&client, &dir, "late.png");
    for acquisition in [&blocked, &unavailable] {
        assert!(matches!(
            client.set_mms_acquisition_part(&acquisition.acquisition_id, "late-part", part),
            Err(Error::Conflict)
        ));
        assert!(
            client
                .mms_acquisition_parts(&acquisition.acquisition_id)
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(client.mms_pending_media_bytes().unwrap(), before_quota);
}

#[test]
fn list_matches_repeated_source_lookup_with_state_reason_and_attachments() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let acquisition = client
        .begin_mms_acquisition(input("lookup-list", Direction::Incoming))
        .unwrap();
    let [first, second] = [
        attachment(&client, &dir, "lookup-first.png"),
        attachment(&client, &dir, "lookup-second.png"),
    ];
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "first", first)
        .unwrap();
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "second", second)
        .unwrap();
    client
        .set_mms_acquisition_state(
            &acquisition.acquisition_id,
            MmsAcquisitionState::Pending,
            Some("waiting for provider"),
        )
        .unwrap();

    let by_source = client
        .begin_mms_acquisition(input("lookup-list", Direction::Incoming))
        .unwrap();
    let listed = client
        .mms_acquisitions(MAX_MMS_ACQUISITIONS)
        .unwrap()
        .into_iter()
        .find(|item| item.acquisition_id == acquisition.acquisition_id)
        .unwrap();

    assert_eq!(by_source, listed);
    assert_eq!(listed.state, MmsAcquisitionState::Pending);
    assert_eq!(listed.reason.as_deref(), Some("waiting for provider"));
    assert_eq!(listed.attachment_ids, vec![first, second]);
}

#[test]
fn source_thread_and_sim_keep_conversations_isolated() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let first = client
        .begin_mms_acquisition(input("1", Direction::Incoming))
        .unwrap();
    let same_thread = client
        .begin_mms_acquisition(input("2", Direction::Incoming))
        .unwrap();
    let mut other_sim = input("3", Direction::Incoming);
    other_sim.source.subscription_id = "sim-2".into();
    let other_sim = client.begin_mms_acquisition(other_sim).unwrap();
    let mut no_thread = input("4", Direction::Incoming);
    no_thread.source.provider_thread_id = None;
    let no_thread = client.begin_mms_acquisition(no_thread).unwrap();
    assert_eq!(first.conversation_id, same_thread.conversation_id);
    assert_ne!(first.conversation_id, other_sim.conversation_id);
    assert_ne!(first.conversation_id, no_thread.conversation_id);
}

#[test]
fn source_and_sim_namespace_same_provider_id_on_completion() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let first = client
        .begin_mms_acquisition(input("same", Direction::Incoming))
        .unwrap();
    let mut other = input("same", Direction::Incoming);
    other.source.subscription_id = "sim-2".into();
    other.source.source_generation = "phone-install-b".into();
    let second = client.begin_mms_acquisition(other).unwrap();
    assert_ne!(first.conversation_id, second.conversation_id);
    client
        .complete_mms_acquisition(&first.acquisition_id)
        .unwrap();
    client
        .complete_mms_acquisition(&second.acquisition_id)
        .unwrap();
}

#[test]
fn thread_anchor_is_immutable_across_late_provider_metadata() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let mut initial = input("anchor", Direction::Incoming);
    initial.source.provider_thread_id = None;
    let acquisition = client.begin_mms_acquisition(initial).unwrap();
    let mut late = input("anchor", Direction::Incoming);
    late.source.provider_thread_id = Some("thread-new".into());
    let updated = client.begin_mms_acquisition(late).unwrap();
    assert_eq!(updated.conversation_id, acquisition.conversation_id);
    assert_eq!(updated.input.source.provider_thread_id, None);
    let threaded = client
        .begin_mms_acquisition(input("threaded", Direction::Incoming))
        .unwrap();
    let mut conflicting = input("threaded", Direction::Incoming);
    conflicting.source.provider_thread_id = Some("different".into());
    assert_eq!(
        client.begin_mms_acquisition(conflicting),
        Err(Error::Conflict)
    );
    assert_eq!(
        client
            .mms_acquisitions(10)
            .unwrap()
            .iter()
            .find(|row| row.acquisition_id == threaded.acquisition_id)
            .unwrap()
            .conversation_id,
        threaded.conversation_id
    );
}

#[test]
fn pending_begin_updates_but_complete_is_immutable_and_outgoing_is_seen_without_command() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let initial = client
        .begin_mms_acquisition(input("10", Direction::Outgoing))
        .unwrap();
    let mut revised = input("10", Direction::Outgoing);
    revised.body = "revised".into();
    assert_eq!(
        client
            .begin_mms_acquisition(revised.clone())
            .unwrap()
            .acquisition_id,
        initial.acquisition_id
    );
    let complete = client
        .complete_mms_acquisition(&initial.acquisition_id)
        .unwrap();
    let mut late = revised;
    late.body = "must not replace".into();
    assert_eq!(
        client.begin_mms_acquisition(late).unwrap().acquisition_id,
        initial.acquisition_id
    );
    let message = only_message(&client, complete.conversation_id);
    assert_eq!(message.payload.body, "revised");
    assert!(message.seen);
    assert_eq!(message.send_state, None);
    assert!(client.pending_commands().unwrap().is_empty());
}

#[test]
fn incomplete_provider_metadata_is_local_until_it_becomes_well_formed() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let mut incomplete = input("partial", Direction::Incoming);
    incomplete.sender_address = None;
    incomplete.body.clear();
    let acquisition = client.begin_mms_acquisition(incomplete.clone()).unwrap();
    assert_eq!(
        client.complete_mms_acquisition(&acquisition.acquisition_id),
        Err(Error::InvalidRequest("MMS sender"))
    );
    incomplete.sender_address = Some(ADDRESS.into());
    incomplete.body = "now complete".into();
    assert_eq!(
        client
            .begin_mms_acquisition(incomplete)
            .unwrap()
            .acquisition_id,
        acquisition.acquisition_id
    );
    client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
}

#[test]
fn checkpoint_is_numeric_monotonic_and_pending_acquisitions_stay_local() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    client
        .set_mms_scan_checkpoint("generation", "sim", false, "9")
        .unwrap();
    client
        .set_mms_scan_checkpoint("generation", "sim", false, "10")
        .unwrap();
    client
        .set_mms_scan_checkpoint("generation", "sim", false, "2")
        .unwrap();
    assert_eq!(
        client
            .mms_scan_checkpoint("generation", "sim", false)
            .unwrap()
            .as_deref(),
        Some("10")
    );
    client
        .begin_mms_acquisition(input("unsealed", Direction::Incoming))
        .unwrap();
    assert!(client.pending_outbox().unwrap().is_empty());
    assert_eq!(
        client.set_mms_scan_checkpoint("generation", "sim", false, "not-a-number"),
        Err(Error::InvalidRequest("MMS checkpoint"))
    );
    assert_eq!(
        client.set_mms_scan_checkpoint("generation", "sim", false, "18446744073709551616"),
        Err(Error::InvalidRequest("MMS checkpoint"))
    );
    client
        .set_mms_scan_checkpoint("generation", "sim", true, "1")
        .unwrap();
    assert_eq!(
        client
            .mms_scan_checkpoint("generation", "sim", true)
            .unwrap()
            .as_deref(),
        Some("1")
    );
}

#[test]
fn imported_capture_is_seen_and_completion_does_not_create_a_command() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let mut historical = input("history", Direction::Incoming);
    historical.imported = true;
    let acquisition = client.begin_mms_acquisition(historical).unwrap();
    let completed = client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    assert!(only_message(&client, completed.conversation_id).seen);
    assert!(client.pending_commands().unwrap().is_empty());
}

#[test]
fn reserved_mms_sequence_survives_interleaved_sms_without_address_hijack() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let mut group = input("reserved", Direction::Incoming);
    group.recipients = vec!["+15555550101".into()];
    let acquisition = client.begin_mms_acquisition(group).unwrap();
    client
        .capture_incoming(IncomingSms {
            conversation_id: Some(ConversationId::new()),
            sender_address: ADDRESS.into(),
            body: "separate SMS".into(),
            provider_message_id: Some("sms-interleaved".into()),
            imported: false,
        })
        .unwrap();
    assert!(
        !client
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap()
            .duplicate
    );
}

#[test]
fn text_only_group_and_attachment_only_mms_complete() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    let mut group = input("group", Direction::Incoming);
    group.recipients = vec!["+15555550101".into(), "+15555550102".into()];
    let group = client.begin_mms_acquisition(group).unwrap();
    let group_completed = client
        .complete_mms_acquisition(&group.acquisition_id)
        .unwrap();
    assert!(!group_completed.duplicate);
    let mut media_only = input("media", Direction::Incoming);
    media_only.body.clear();
    let media_only = client.begin_mms_acquisition(media_only).unwrap();
    let part = attachment(&client, &dir, "media-only.png");
    client
        .set_mms_acquisition_part(&media_only.acquisition_id, "1", part)
        .unwrap();
    let media_completed = client
        .complete_mms_acquisition(&media_only.acquisition_id)
        .unwrap();
    assert!(!media_completed.duplicate);
    assert!(client.mms_acquisitions(10).unwrap().is_empty());
    let messages = client.messages(group_completed.conversation_id).unwrap();
    assert_eq!(
        group_completed.conversation_id,
        media_completed.conversation_id
    );
    assert_eq!(messages.len(), 2);
    let group_message = messages
        .iter()
        .find(|message| message.payload.record.message_id == group_completed.message_id)
        .unwrap();
    assert_eq!(group_message.payload.body, "hello");
    assert_eq!(
        group_message.payload.record.message_id,
        group_completed.message_id
    );
    let media_message = messages
        .iter()
        .find(|message| message.payload.record.message_id == media_completed.message_id)
        .unwrap();
    assert_eq!(media_message.payload.body, "");
    assert_eq!(
        media_message.payload.record.message_id,
        media_completed.message_id
    );
    assert_eq!(
        client
            .mms_acquisition_parts(&media_only.acquisition_id)
            .unwrap()[0]
            .attachment_id,
        part
    );
}

#[test]
fn acquisition_count_limit_rejects_without_eviction() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "gateway", &vault), &vault);
    for number in 0..1_000 {
        client
            .begin_mms_acquisition(input(&number.to_string(), Direction::Incoming))
            .unwrap();
    }
    assert_eq!(
        client.begin_mms_acquisition(input("overflow", Direction::Incoming)),
        Err(Error::MmsAcquisitionLimit)
    );
    assert_eq!(client.mms_acquisitions(1_001).unwrap().len(), 1_000);
}

#[test]
fn a_one_to_one_text_reply_in_an_mms_thread_is_queued_as_plain_text() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway-route", &vault);
    let client = unlocked(&config(&dir, "desktop", &vault), &vault);
    let conversation = ConversationId::new();
    client
        .capture_incoming_mms(IncomingMms {
            conversation_id: Some(conversation),
            sender_address: ADDRESS.into(),
            body: "old picture".into(),
            provider_message_id: Some("old-mms".into()),
            imported: false,
            attachment_ids: vec![],
            recipients: vec![],
            subject: None,
        })
        .unwrap();
    let draft = client.create_compose_draft(Some(conversation)).unwrap();
    let draft = client
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                group_name: None,
                text: "reply".into(),
                recipients: vec![ADDRESS.into()],
                attachment_ids: vec![],
                route: Some(route(&gateway_cfg)),
            },
        )
        .unwrap();
    assert_eq!(
        client.send_compose_draft_checked_transport(draft.draft_id, draft.revision, Transport::Mms),
        Err(Error::InvalidRequest("compose transport changed"))
    );
    let queued = client
        .send_compose_draft_checked_transport(draft.draft_id, draft.revision, Transport::Sms)
        .unwrap();
    assert_eq!(
        client
            .messages(conversation)
            .unwrap()
            .iter()
            .find(|m| m.payload.record.message_id == queued.message_id)
            .unwrap()
            .payload
            .transport,
        Transport::Sms
    );
}

#[test]
fn queue_mms_rejects_an_oversized_subject() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let gateway_cfg = config(&dir, "gateway-route", &vault);
    let client = unlocked(&config(&dir, "desktop", &vault), &vault);
    assert_eq!(
        client.queue_mms(
            OutgoingMms {
                conversation_id: ConversationId::new(),
                recipients: vec![ADDRESS.into()],
                body: "body".into(),
                attachment_ids: vec![],
                subject: Some("x".repeat(65_537)),
            },
            route(&gateway_cfg)
        ),
        Err(Error::InvalidRequest("subject"))
    );
}

#[test]
fn sent_provider_acquisition_reconciles_exact_transaction_to_existing_mms() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop-send", &vault);
    let gateway_cfg = config(&dir, "gateway-send", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let conversation = ConversationId::new();
    let queued = desktop
        .queue_mms(
            OutgoingMms {
                conversation_id: conversation,
                recipients: vec![ADDRESS.into()],
                body: "sent once".into(),
                attachment_ids: vec![],
                subject: Some("subject".into()),
            },
            route(&gateway_cfg),
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&desktop);
    assert_eq!(server.sync(&gateway).applied, 1);
    assert!(matches!(
        gateway.begin_send_attempt(queued.command_id).unwrap(),
        PermitDecision::Permit(_)
    ));
    gateway
        .record_send_result(queued.command_id, SendResult::Sent)
        .unwrap();

    let mut provider = input("provider-sent", Direction::Outgoing);
    provider.transaction_id = Some(format!("peppy-{}", queued.command_id));
    let acquisition = gateway.begin_mms_acquisition(provider).unwrap();
    let outbox_before_reconciliation = gateway.pending_outbox().unwrap().len();
    let captured = gateway
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    assert_eq!(captured.message_id, queued.message_id);
    assert_eq!(captured.conversation_id, conversation);
    let messages = gateway.messages(conversation).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].payload.provider_message_id, None);
    assert_eq!(messages[0].payload.mms_context, None);

    let snapshot = gateway
        .begin_snapshot(Cursor(1), 1, SnapshotPurpose::Resync)
        .unwrap();
    gateway
        .append_snapshot_page(
            snapshot.generation,
            &[SnapshotRecord {
                cursor: Cursor(1),
                envelope: server.log[0].clone(),
            }],
        )
        .unwrap();
    gateway.finish_snapshot(snapshot.generation).unwrap();
    let replay = gateway.apply_pending(100).unwrap();
    assert_eq!((replay.applied, replay.quarantined), (0, 0));

    assert_eq!(
        gateway.pending_outbox().unwrap().len(),
        outbox_before_reconciliation,
        "reconciliation must not publish another message or command"
    );
}

#[test]
fn legacy_incoming_mms_capture_validates_recipients_and_subject() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "legacy-mms", &vault), &vault);
    let make = |recipients: Vec<String>, subject: Option<String>| IncomingMms {
        conversation_id: Some(ConversationId::new()),
        sender_address: ADDRESS.into(),
        body: "body".into(),
        provider_message_id: None,
        imported: false,
        attachment_ids: vec![],
        recipients,
        subject,
    };
    assert_eq!(
        client.capture_incoming_mms(make(vec!["x".repeat(257)], None)),
        Err(Error::InvalidRequest("address"))
    );
    assert_eq!(
        client.capture_incoming_mms(make(vec![], Some("x".repeat(65_537)))),
        Err(Error::InvalidRequest("subject"))
    );
}

#[test]
fn capture_read_mms_replays_seen_before_the_message_while_false_stays_unread() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let phone = unlocked(&config(&dir, "gateway", &vault), &vault);
    let desktop = unlocked(&config(&dir, "desktop", &vault), &vault);
    enable_phone_read(&phone);
    let mut read = input("read", Direction::Incoming);
    read.observed_at_ms = now_ms();
    read.provider_read = Some(true);
    let acquisition = phone.begin_mms_acquisition(read).unwrap();
    let captured = phone
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();

    let envelopes = phone.pending_outbox().unwrap();
    assert_eq!(envelopes.len(), 2);
    assert!(envelopes[0].producer_sequence < envelopes[1].producer_sequence);
    for (index, envelope) in envelopes.iter().enumerate() {
        desktop.ingest(envelope, Cursor(index as u64 + 1)).unwrap();
        desktop.apply_pending(100).unwrap();
        phone.ack_outbox(envelope.envelope_id).unwrap();
        if index == 0 {
            assert!(
                desktop
                    .messages(captured.conversation_id)
                    .map(|messages| messages.is_empty())
                    .unwrap_or(true),
                "the first envelope must be the ReadState, not the message"
            );
        }
    }
    assert!(only_message(&desktop, captured.conversation_id).seen);
    assert!(desktop.pending_banner_candidates(10).unwrap().is_empty());
    assert!(
        phone
            .pending_phone_read_effects(100, 100)
            .unwrap()
            .is_empty()
    );

    let mut unread = input("false", Direction::Incoming);
    unread.observed_at_ms = now_ms();
    unread.provider_read = Some(false);
    let acquisition = phone.begin_mms_acquisition(unread).unwrap();
    let captured = phone
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    let message = phone.pending_outbox().unwrap().pop().unwrap();
    desktop.ingest(&message, Cursor(3)).unwrap();
    desktop.apply_pending(100).unwrap();
    let received = desktop
        .messages(captured.conversation_id)
        .unwrap()
        .into_iter()
        .find(|message| message.payload.record.message_id == captured.message_id)
        .unwrap();
    assert!(!received.seen);
    assert_eq!(desktop.pending_banner_candidates(10).unwrap().len(), 1);
}

#[test]
fn reconciled_mms_provider_read_publishes_one_read_state_after_the_existing_message() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let phone = unlocked(&config(&dir, "gateway", &vault), &vault);
    let desktop = unlocked(&config(&dir, "desktop", &vault), &vault);
    enable_phone_read(&phone);
    let mut first = input("same", Direction::Incoming);
    first.observed_at_ms = now_ms();
    let acquisition = phone.begin_mms_acquisition(first.clone()).unwrap();
    let captured = phone
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    let mut refreshed = first;
    refreshed.provider_read = Some(true);
    let reconciled = phone.begin_mms_acquisition(refreshed.clone()).unwrap();
    assert_eq!(reconciled.state, MmsAcquisitionState::Complete);
    assert_eq!(
        phone.begin_mms_acquisition(refreshed).unwrap().state,
        MmsAcquisitionState::Complete
    );

    let envelopes = phone.pending_outbox().unwrap();
    assert_eq!(envelopes.len(), 2);
    assert!(envelopes[0].producer_sequence < envelopes[1].producer_sequence);
    for (index, envelope) in envelopes.iter().enumerate() {
        desktop.ingest(envelope, Cursor(index as u64 + 1)).unwrap();
        desktop.apply_pending(100).unwrap();
    }
    assert!(only_message(&phone, captured.conversation_id).seen);
    assert!(only_message(&desktop, captured.conversation_id).seen);
}

#[test]
fn media_held_mms_returns_its_read_state_before_uploading_the_message() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let phone = unlocked(&config(&dir, "gateway", &vault), &vault);
    let desktop = unlocked(&config(&dir, "desktop", &vault), &vault);
    enable_phone_read(&phone);
    let mut row = input("held-read", Direction::Incoming);
    row.observed_at_ms = now_ms();
    row.provider_read = Some(true);
    let acquisition = phone.begin_mms_acquisition(row).unwrap();
    let part = attachment(&phone, &dir, "held-read.png");
    phone
        .set_mms_acquisition_part(&acquisition.acquisition_id, "part", part)
        .unwrap();
    let captured = phone
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();

    let read_state = phone.pending_outbox_batch(10).unwrap();
    assert_eq!(
        read_state.len(),
        1,
        "media-held message must not block ReadState"
    );
    desktop.ingest(&read_state[0], Cursor(1)).unwrap();
    desktop.apply_pending(100).unwrap();
    phone
        .mark_attachment_uploaded(part, &uuid::Uuid::new_v4().to_string())
        .unwrap();
    let message = phone.pending_outbox_batch(10).unwrap();
    assert_eq!(message.len(), 2);
    let message = message
        .into_iter()
        .find(|envelope| envelope.envelope_id != read_state[0].envelope_id)
        .unwrap();
    desktop.ingest(&message, Cursor(2)).unwrap();
    desktop.apply_pending(100).unwrap();
    assert!(only_message(&desktop, captured.conversation_id).seen);
    assert!(desktop.pending_banner_candidates(10).unwrap().is_empty());
}

#[test]
fn own_send_with_media_reconciles_at_begin_without_copy_or_payload_rewrite() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop-media-send", &vault);
    let gateway_cfg = config(&dir, "gateway-media-send", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let source = dir.path().join("command-media.png");
    fs::write(&source, b"real command media").unwrap();
    let media = desktop
        .prepare_attachment(&source, "image/png", "command.png")
        .unwrap();
    let conversation = ConversationId::new();
    let queued = desktop
        .queue_mms(
            OutgoingMms {
                conversation_id: conversation,
                recipients: vec![ADDRESS.into()],
                body: "sent with media".into(),
                attachment_ids: vec![media.attachment_id],
                subject: None,
            },
            route(&gateway_cfg),
        )
        .unwrap();
    let ciphertext = fs::read(desktop.native_cipher_file(media.attachment_id).unwrap()).unwrap();
    desktop
        .mark_attachment_uploaded(media.attachment_id, &uuid::Uuid::new_v4().to_string())
        .unwrap();
    let mut server = Server::default();
    server.upload(&desktop);
    assert_eq!(server.sync(&gateway).applied, 1);
    let downloaded = dir.path().join("gateway-command-media.bin");
    fs::write(&downloaded, ciphertext).unwrap();
    gateway
        .install_downloaded_attachment(media.attachment_id, &downloaded)
        .unwrap();
    assert!(matches!(
        gateway.begin_send_attempt(queued.command_id).unwrap(),
        PermitDecision::Permit(_)
    ));
    gateway
        .record_send_result(queued.command_id, SendResult::Sent)
        .unwrap();

    let before_uploads = gateway.pending_uploads().unwrap();
    let before_quota = gateway.mms_pending_media_bytes().unwrap();
    let mut provider = input("provider-media-sent", Direction::Outgoing);
    provider.source.provider_thread_id = Some("provider-thread-media".into());
    provider.transaction_id = Some(format!("peppy-{}", queued.command_id));
    let acquisition = gateway.begin_mms_acquisition(provider).unwrap();
    assert_eq!(acquisition.state, MmsAcquisitionState::Complete);
    assert_eq!(
        gateway
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap()
            .message_id,
        queued.message_id
    );
    assert_eq!(acquisition.conversation_id, conversation);
    assert!(acquisition.attachment_ids.is_empty());
    assert_eq!(gateway.mms_pending_media_bytes().unwrap(), before_quota);
    assert_eq!(gateway.pending_uploads().unwrap(), before_uploads);
    let original = only_message(&gateway, conversation);
    assert_eq!(original.payload.provider_message_id, None);
    assert_eq!(original.payload.mms_context, None);

    let mut reply = input("provider-incoming-reply", Direction::Incoming);
    reply.source.provider_thread_id = Some("provider-thread-media".into());
    assert_eq!(
        gateway
            .begin_mms_acquisition(reply)
            .unwrap()
            .conversation_id,
        conversation
    );
}

#[test]
fn command_media_demand_is_limited_to_the_live_designated_gateway() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "demand-desktop", &vault);
    let gateway_cfg = config(&dir, "demand-gateway", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let other = unlocked(&config(&dir, "demand-other", &vault), &vault);
    let source = dir.path().join("demand.png");
    fs::write(&source, b"demand media").unwrap();
    let media = desktop
        .prepare_attachment(&source, "image/png", "demand.png")
        .unwrap();
    desktop
        .queue_mms(
            OutgoingMms {
                conversation_id: ConversationId::new(),
                recipients: vec![ADDRESS.into()],
                body: String::new(),
                attachment_ids: vec![media.attachment_id],
                subject: None,
            },
            route(&gateway_cfg),
        )
        .unwrap();
    desktop
        .mark_attachment_uploaded(media.attachment_id, &uuid::Uuid::new_v4().to_string())
        .unwrap();
    let mut server = Server::default();
    server.upload(&desktop);
    assert_eq!(server.sync(&other).applied, 1);
    assert!(
        !other
            .attachment_download_requested(media.attachment_id)
            .unwrap()
    );
    assert_eq!(server.sync(&gateway).applied, 1);
    assert!(
        gateway
            .attachment_download_requested(media.attachment_id)
            .unwrap()
    );
}

#[test]
fn late_own_send_reconciliation_unlinks_and_discards_partial_copies() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop-late", &vault);
    let gateway_cfg = config(&dir, "gateway-late", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let gateway = unlocked(&gateway_cfg, &vault);
    let conversation = ConversationId::new();
    let queued = desktop
        .queue_mms(
            OutgoingMms {
                conversation_id: conversation,
                recipients: vec![ADDRESS.into()],
                body: "late evidence".into(),
                attachment_ids: vec![],
                subject: None,
            },
            route(&gateway_cfg),
        )
        .unwrap();
    let mut server = Server::default();
    server.upload(&desktop);
    server.sync(&gateway);

    let mut provider = input("partial-own", Direction::Outgoing);
    provider.source.provider_thread_id = Some("late-thread".into());
    let partial = gateway.begin_mms_acquisition(provider.clone()).unwrap();
    let mut waiting_reply = input("waiting-reply", Direction::Incoming);
    waiting_reply.source.provider_thread_id = Some("late-thread".into());
    let waiting = gateway.begin_mms_acquisition(waiting_reply).unwrap();
    assert_eq!(waiting.conversation_id, partial.conversation_id);

    let copied = attachment(&gateway, &dir, "copied-own.png");
    gateway
        .set_mms_acquisition_part(&partial.acquisition_id, "provider-part", copied)
        .unwrap();
    assert_eq!(gateway.mms_pending_media_bytes().unwrap(), 9);

    assert!(matches!(
        gateway.begin_send_attempt(queued.command_id).unwrap(),
        PermitDecision::Permit(_)
    ));
    provider.transaction_id = Some(format!("peppy-{}", queued.command_id));
    let linked = gateway.begin_mms_acquisition(provider).unwrap();
    assert_eq!(linked.state, MmsAcquisitionState::Complete);
    assert_eq!(linked.conversation_id, conversation);
    assert!(linked.attachment_ids.is_empty());
    assert_eq!(gateway.mms_pending_media_bytes().unwrap(), 0);
    assert_eq!(gateway.attachment_info(copied), Err(Error::NotFound));
    let migrated = gateway
        .mms_acquisitions(MAX_MMS_ACQUISITIONS)
        .unwrap()
        .into_iter()
        .find(|item| item.acquisition_id == waiting.acquisition_id)
        .unwrap();
    assert_eq!(migrated.conversation_id, conversation);

    let mut later_reply = input("later-reply", Direction::Incoming);
    later_reply.source.provider_thread_id = Some("late-thread".into());
    assert_eq!(
        gateway
            .begin_mms_acquisition(later_reply)
            .unwrap()
            .conversation_id,
        conversation
    );
}

#[test]
fn ambiguous_peppy_transaction_is_terminal_without_media_quota() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "ambiguous", &vault), &vault);
    let mut provider = input("ambiguous-provider", Direction::Outgoing);
    provider.transaction_id = Some(format!("peppy-{}", uuid::Uuid::new_v4()));
    let acquisition = client.begin_mms_acquisition(provider).unwrap();
    assert_eq!(acquisition.state, MmsAcquisitionState::Unavailable);
    assert_eq!(
        acquisition.reason.as_deref(),
        Some("transaction id reconciliation unavailable")
    );
    assert!(acquisition.attachment_ids.is_empty());
    assert_eq!(client.mms_pending_media_bytes().unwrap(), 0);
}

#[test]
fn terminal_history_retains_newest_observed_rows_without_consuming_active_capacity() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "terminal-history", &vault), &vault);
    let mut newest = input("newest-terminal", Direction::Incoming);
    newest.subject = Some("x".repeat(65_537));
    newest.observed_at_ms = 10_000;
    let newest_id = client
        .begin_mms_acquisition(newest.clone())
        .unwrap()
        .acquisition_id;
    let mut oldest_id = None;
    for number in 0..=MAX_MMS_ACQUISITIONS {
        let mut terminal = input(&format!("terminal-{number}"), Direction::Incoming);
        terminal.subject = Some("x".repeat(65_537));
        terminal.observed_at_ms = i64::try_from(number).unwrap() + 1;
        let acquisition = client.begin_mms_acquisition(terminal).unwrap();
        if number == 0 {
            oldest_id = Some(acquisition.acquisition_id);
        }
        assert_eq!(acquisition.state, MmsAcquisitionState::Unavailable);
    }
    let active = client
        .begin_mms_acquisition(input("new-active", Direction::Incoming))
        .unwrap();
    assert_eq!(active.state, MmsAcquisitionState::Pending);
    let visible = client.mms_acquisitions(MAX_MMS_ACQUISITIONS).unwrap();
    assert!(
        visible
            .iter()
            .any(|row| row.acquisition_id == active.acquisition_id)
    );
    assert_eq!(
        client.begin_mms_acquisition(newest).unwrap().acquisition_id,
        newest_id
    );
    assert!(visible.iter().any(|row| {
        row.input.source.provider_message_id == format!("terminal-{MAX_MMS_ACQUISITIONS}")
            && row.reason.as_deref() == Some("provider metadata unavailable")
    }));

    let mut first_again = input("terminal-0", Direction::Incoming);
    first_again.subject = Some("x".repeat(65_537));
    assert_ne!(
        client
            .begin_mms_acquisition(first_again)
            .unwrap()
            .acquisition_id,
        oldest_id.unwrap()
    );
}

#[test]
fn blocked_mapped_media_is_released_and_manual_recheck_recopies_once() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "blocked-mapped", &vault), &vault);
    let plans = client
        .plan_mms_backfill_scans("phone-install-a", "sim-1", "1")
        .unwrap();
    let history_bound = plans
        .iter()
        .find(|plan| plan.phase == MmsBackfillPhase::History)
        .unwrap()
        .history_upper_bound
        .clone()
        .unwrap();
    let acquisition = client
        .begin_mms_acquisition(input("blocked-mapped", Direction::Incoming))
        .unwrap();
    let original = attachment(&client, &dir, "blocked-original.png");
    let thumbnail = attachment(&client, &dir, "blocked-thumbnail.png");
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "part", original)
        .unwrap();
    client
        .set_mms_acquisition_part_metadata(
            &acquisition.acquisition_id,
            "part",
            None,
            None,
            None,
            Some(thumbnail),
        )
        .unwrap();

    client
        .set_mms_acquisition_state(
            &acquisition.acquisition_id,
            MmsAcquisitionState::Blocked,
            Some("terminal provider limitation"),
        )
        .unwrap();

    assert!(
        client
            .mms_acquisition_parts(&acquisition.acquisition_id)
            .unwrap()
            .is_empty()
    );
    assert_eq!(client.mms_pending_media_bytes().unwrap(), 0);
    assert_eq!(client.attachment_info(original), Err(Error::NotFound));
    assert_eq!(client.attachment_info(thumbnail), Err(Error::NotFound));
    assert!(
        client
            .finish_mms_backfill_phase(
                "phone-install-a",
                "sim-1",
                MmsBackfillPhase::History,
                &history_bound,
                true,
            )
            .unwrap()
    );

    assert_eq!(
        client
            .request_mms_recheck("phone-install-a", "sim-1", 1)
            .unwrap(),
        1
    );
    let reopened = client
        .begin_mms_acquisition(input("blocked-mapped", Direction::Incoming))
        .unwrap();
    assert_eq!(reopened.acquisition_id, acquisition.acquisition_id);
    let recopied = attachment(&client, &dir, "recopied-original.png");
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "part", recopied)
        .unwrap();
    let captured = client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap();
    assert!(!captured.duplicate);
    assert_eq!(client.messages(captured.conversation_id).unwrap().len(), 1);
}
