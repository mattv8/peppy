use crate::common::*;

const PEER: &str = "+12025550123";

fn observation() -> RcsMappingObservation {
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
        google_conversation_id: "conversation-local".into(),
        google_candidate_count: 1,
        participants: vec![RcsParticipantObservation {
            identity: PEER.into(),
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
            current_settings_sims: vec![outgoing],
            settings_validated_at_ms: 1_000,
            conversation_observed_at_ms: 1_000,
        },
        identity_region: "US".into(),
        observed_at_ms: 1_000,
        context_revision: 1,
        link_generation: 1,
        session_generation: 1,
        canonicalizer_revision: 1,
        mapping_revision: 1,
        link_state: RcsLinkState::Linked,
    }
}

fn peer_sms(conversation_id: ConversationId, body: &str) -> OutgoingSms {
    OutgoingSms {
        conversation_id,
        recipients: vec![PEER.into()],
        body: body.into(),
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    sender: Client,
    gateway: Client,
    other: Client,
    gateway_config: ClientConfig,
    other_config: ClientConfig,
    server: Server,
    rcs: ConversationId,
    sibling: ConversationId,
    orphan: Option<ComposeDraft>,
}

impl Fixture {
    fn new(available: bool) -> Self {
        Self::with_orphan(available, false)
    }

    fn with_orphan(available: bool, make_orphan: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new();
        let sender_config = config(&dir, "sender", &vault);
        let gateway_config = config(&dir, "gateway", &vault);
        let other_config = config(&dir, "other", &vault);
        let sender = unlocked(&sender_config, &vault);
        let gateway = unlocked(&gateway_config, &vault);
        let other = unlocked(&other_config, &vault);
        let orphan = make_orphan.then(|| {
            sender
                .save_new_compose_draft(ComposeDraftUpdate {
                    text: "orphan".into(),
                    recipients: vec![PEER.into()],
                    attachment_ids: vec![],
                    route: Some(route(&gateway_config)),
                    group_name: None,
                })
                .unwrap()
        });
        let rcs = gateway
            .capture_incoming(IncomingSms {
                sender_address: PEER.into(),
                ..incoming("rcs", "rcs")
            })
            .unwrap()
            .conversation_id;
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
            .unwrap();
        assert!(matches!(
            gateway.verify_rcs_mapping(&observation(), 1_000).unwrap(),
            RcsMappingOutcome::Mapped(_)
        ));
        gateway
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: gateway_config.device_id,
                    state: RcsCapabilityState::Linked,
                    availability: available,
                    health: true,
                    phone_responsive: available,
                    observed_at_ms: 1_000,
                    capability_revision: 2,
                    feature_bits: 1,
                    linked_since_ms: Some(1_000),
                },
                &[RcsEligibilityProjection {
                    conversation_id: rcs,
                    gateway_device_id: gateway_config.device_id,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 1,
                    observed_at_ms: 1_000,
                }],
                1_000,
            )
            .unwrap();
        let mut server = Server::default();
        server.upload(&gateway);
        server.sync(&sender);
        let sibling = ConversationId::new();
        sender
            .capture_incoming(IncomingSms {
                conversation_id: Some(sibling),
                sender_address: PEER.into(),
                body: "sibling".into(),
                provider_message_id: Some("sibling".into()),
                imported: false,
            })
            .unwrap();
        Self {
            _dir: dir,
            sender,
            gateway,
            other,
            gateway_config,
            other_config,
            server,
            rcs,
            sibling,
            orphan,
        }
    }

    fn draft(&self, attachment_ids: Vec<AttachmentId>) -> ComposeDraft {
        let draft = self
            .sender
            .create_compose_draft(Some(self.sibling))
            .unwrap();
        self.sender
            .save_compose_draft(
                draft.draft_id,
                draft.revision,
                ComposeDraftUpdate {
                    text: "draft reply".into(),
                    recipients: vec![PEER.into()],
                    attachment_ids,
                    route: Some(route(&self.gateway_config)),
                    group_name: None,
                },
            )
            .unwrap()
    }
}

#[test]
fn orphan_draft_releases_recipients_when_redirected() {
    let f = Fixture::with_orphan(true, true);
    let draft = f.orphan.as_ref().unwrap();
    assert!(f.sender.messages(draft.conversation_id).unwrap().is_empty());
    let queued = f
        .sender
        .send_compose_draft_with_options(draft.draft_id, draft.revision, Default::default())
        .unwrap();
    assert_eq!(queued.conversation_id, f.rcs);
    assert!(
        f.sender
            .compose_draft(draft.draft_id)
            .unwrap()
            .unwrap()
            .recipients
            .is_empty()
    );
}

#[test]
fn send_again_uses_linked_gateway_conversation_and_records_copy() {
    let mut f = Fixture::new(true);
    let target = f.sender.messages(f.sibling).unwrap()[0]
        .payload
        .record
        .message_id;
    let draft = f.sender.create_compose_draft(Some(f.sibling)).unwrap();
    let draft = f
        .sender
        .save_compose_draft(
            draft.draft_id,
            draft.revision,
            ComposeDraftUpdate {
                text: "again".into(),
                recipients: vec![PEER.into()],
                attachment_ids: vec![],
                route: Some(route(&f.other_config)),
                group_name: None,
            },
        )
        .unwrap();
    let original = f
        .sender
        .send_compose_draft_with_options(
            draft.draft_id,
            draft.revision,
            ComposeSendOptions {
                reply_to: Some(target),
                ..Default::default()
            },
        )
        .unwrap();
    f.server.upload(&f.sender);
    let records: Vec<_> = f
        .server
        .log
        .iter()
        .enumerate()
        .map(|(index, envelope)| SnapshotRecord {
            cursor: Cursor(index as u64 + 1),
            envelope: envelope.clone(),
        })
        .collect();
    let session = f
        .other
        .begin_snapshot(
            Cursor(records.len() as u64),
            records.len() as u64,
            SnapshotPurpose::Resync,
        )
        .unwrap();
    f.other
        .append_snapshot_page(session.generation, &records)
        .unwrap();
    f.other.finish_snapshot(session.generation).unwrap();
    f.other.apply_pending(usize::MAX).unwrap();
    assert_eq!(f.other.retire_swallowed_commands().unwrap(), 1);
    f.server.upload(&f.other);
    f.server.sync(&f.sender);
    assert_eq!(
        f.sender.conversation_redirect(f.sibling).unwrap(),
        Some(f.rcs)
    );
    assert_eq!(
        f.sender
            .message_by_id(original.message_id)
            .unwrap()
            .unwrap()
            .send_state,
        Some(SendState::FailedBeforeSubmission)
    );
    let queued = f
        .sender
        .send_again(original.message_id, route(&f.gateway_config))
        .unwrap();
    assert_eq!(queued.conversation_id, f.rcs);
    let old = f
        .sender
        .message_by_id(original.message_id)
        .unwrap()
        .unwrap();
    assert_eq!(old.sent_again_message_id, Some(queued.message_id));
    assert_eq!(old.sent_again_conversation_id, Some(f.rcs));
    assert_eq!(
        f.sender
            .message_by_id(queued.message_id)
            .unwrap()
            .unwrap()
            .payload
            .reply_to,
        Some(target)
    );
    f.server.upload(&f.sender);
    f.server.sync(&f.gateway);
    let mut fresh_observation = observation();
    fresh_observation.mapping_revision = 2;
    let (outcome, retired) = f
        .gateway
        .verify_rcs_send_mapping_with_retirement(&fresh_observation, queued.command_id, 1_000)
        .unwrap();
    assert!(!retired);
    assert!(
        matches!(&outcome, RcsMappingOutcome::Mapped(mapping) if mapping.conversation_id == f.rcs),
        "{outcome:?}"
    );
}

#[test]
fn unlinked_gateway_keeps_the_sibling() {
    let f = Fixture::new(true);
    let original = f
        .sender
        .queue_send(peer_sms(f.sibling, "again"), route(&f.other_config))
        .unwrap();
    let queued = f
        .sender
        .send_again(original.message_id, route(&f.other_config))
        .unwrap();
    assert_eq!(queued.conversation_id, f.sibling);
}

#[test]
fn health_blip_does_not_change_send_routing() {
    let f = Fixture::new(false);
    let gateway_route = route(&f.gateway_config);
    assert_eq!(
        f.sender
            .match_send_conversation(&[PEER.into()], &gateway_route)
            .unwrap(),
        Some(f.rcs)
    );
    let original = f
        .sender
        .queue_send(peer_sms(f.sibling, "again"), route(&f.other_config))
        .unwrap();
    assert_eq!(
        f.sender
            .send_again(original.message_id, gateway_route)
            .unwrap()
            .conversation_id,
        f.rcs
    );
    let draft = f.draft(vec![]);
    assert_eq!(
        f.sender
            .send_compose_draft(draft.draft_id, draft.revision)
            .unwrap()
            .conversation_id,
        f.rcs
    );
}

#[test]
fn send_again_to_unmerged_rcs_thread_drops_reply() {
    let f = Fixture::new(true);
    let target = f.sender.messages(f.sibling).unwrap()[0]
        .payload
        .record
        .message_id;
    let initial = f.sender.create_compose_draft(Some(f.sibling)).unwrap();
    let draft = f
        .sender
        .save_compose_draft(
            initial.draft_id,
            initial.revision,
            ComposeDraftUpdate {
                text: "reply".into(),
                recipients: vec![PEER.into()],
                attachment_ids: vec![],
                route: Some(route(&f.other_config)),
                group_name: None,
            },
        )
        .unwrap();
    let original = f
        .sender
        .send_compose_draft_with_options(
            draft.draft_id,
            draft.revision,
            ComposeSendOptions {
                reply_to: Some(target),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(f.sender.conversation_redirect(f.sibling).unwrap(), None);
    let copy = f
        .sender
        .send_again(original.message_id, route(&f.gateway_config))
        .unwrap();
    assert_eq!(copy.conversation_id, f.rcs);
    assert_eq!(
        f.sender
            .message_by_id(copy.message_id)
            .unwrap()
            .unwrap()
            .payload
            .reply_to,
        None
    );
}

#[test]
fn send_again_on_same_thread_preserves_reply() {
    let f = Fixture::new(true);
    let target = f.sender.messages(f.sibling).unwrap()[0]
        .payload
        .record
        .message_id;
    let initial = f.sender.create_compose_draft(Some(f.sibling)).unwrap();
    let draft = f
        .sender
        .save_compose_draft(
            initial.draft_id,
            initial.revision,
            ComposeDraftUpdate {
                text: "reply".into(),
                recipients: vec![PEER.into()],
                attachment_ids: vec![],
                route: Some(route(&f.other_config)),
                group_name: None,
            },
        )
        .unwrap();
    let original = f
        .sender
        .send_compose_draft_with_options(
            draft.draft_id,
            draft.revision,
            ComposeSendOptions {
                reply_to: Some(target),
                ..Default::default()
            },
        )
        .unwrap();
    let copy = f
        .sender
        .send_again(original.message_id, route(&f.other_config))
        .unwrap();
    assert_eq!(copy.conversation_id, f.sibling);
    assert_eq!(
        f.sender
            .message_by_id(copy.message_id)
            .unwrap()
            .unwrap()
            .payload
            .reply_to,
        Some(target)
    );
}

#[test]
fn send_again_drops_stale_foreign_reply_on_same_thread() {
    let f = Fixture::new(true);
    let foreign = f
        .sender
        .capture_incoming(IncomingSms {
            conversation_id: Some(ConversationId::new()),
            sender_address: "+12025550999".into(),
            ..incoming("foreign", "foreign")
        })
        .unwrap()
        .message_id;
    let original = f
        .sender
        .queue_send(peer_sms(f.sibling, "retry"), route(&f.other_config))
        .unwrap();
    let db = rusqlite::Connection::open(f._dir.path().join("sender.db")).unwrap();
    let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    db.execute_batch(&format!(
        "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
    ))
    .unwrap();
    let payload: String = db
        .query_row(
            "SELECT payload FROM messages WHERE id=?",
            [original.message_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let mut payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
    payload["reply_to"] = serde_json::json!(foreign);
    db.execute(
        "UPDATE messages SET payload=? WHERE id=?",
        rusqlite::params![payload.to_string(), original.message_id.to_string()],
    )
    .unwrap();
    db.execute("INSERT INTO send_status(command_id,producer_device_id,producer_sequence,state,status_at_ms,refusal_reason) VALUES(?,?,1,'failed_before_submission',NULL,NULL)",
        rusqlite::params![original.command_id.to_string(), f.other_config.device_id.to_string()]).unwrap();
    assert_eq!(
        f.sender
            .message_by_id(original.message_id)
            .unwrap()
            .unwrap()
            .payload
            .reply_to,
        Some(foreign)
    );
    let copy = f
        .sender
        .send_again(original.message_id, route(&f.other_config))
        .unwrap();
    assert_eq!(copy.conversation_id, f.sibling);
    assert_eq!(
        f.sender
            .message_by_id(copy.message_id)
            .unwrap()
            .unwrap()
            .payload
            .reply_to,
        None
    );
}

#[test]
fn quick_reply_retry_reconciles_against_resolved_conversation() {
    let f = Fixture::new(true);
    let input = QuickReplyInput {
        command_id: CommandId::new(),
        conversation_id: f.sibling,
        body: "reply".into(),
        route: route(&f.gateway_config),
        expected_transport: Transport::Sms,
        expected_member_revision: None,
    };
    let queued = f.sender.queue_quick_reply(input.clone()).unwrap();
    assert_eq!(queued.conversation_id, f.rcs);
    assert_eq!(
        f.sender.reconcile_quick_reply(&input).unwrap(),
        Some(queued.clone())
    );
    let mut wrong = input.clone();
    wrong.conversation_id = f.rcs;
    assert!(matches!(
        f.sender.reconcile_quick_reply(&wrong),
        Err(Error::ExistingCommandConflict)
    ));
    assert!(matches!(
        f.sender.queue_quick_reply(wrong),
        Err(Error::ExistingCommandConflict)
    ));
    assert_eq!(f.sender.queue_quick_reply(input).unwrap(), queued);
}

#[test]
fn quick_reply_reconciles_after_origin_sibling_merges() {
    let f = Fixture::new(true);
    let other_sibling = ConversationId::new();
    f.sender
        .capture_incoming(IncomingSms {
            conversation_id: Some(other_sibling),
            sender_address: PEER.into(),
            body: "sibling-2".into(),
            provider_message_id: Some("sibling-2".into()),
            imported: false,
        })
        .unwrap();
    let mut ids = [f.sibling, other_sibling];
    ids.sort_by_key(ToString::to_string);
    let [survivor, merged_source] = ids;
    let input = QuickReplyInput {
        command_id: CommandId::new(),
        conversation_id: merged_source,
        body: "reply".into(),
        route: route(&f.gateway_config),
        expected_transport: Transport::Sms,
        expected_member_revision: None,
    };
    let queued = f.sender.queue_quick_reply(input.clone()).unwrap();
    assert_eq!(queued.conversation_id, f.rcs);
    while f.sender.converge_conversations(100).unwrap() {}
    assert_eq!(
        f.sender.conversation_redirect(merged_source).unwrap(),
        Some(f.rcs)
    );
    assert_eq!(
        f.sender.conversation_redirect(survivor).unwrap(),
        Some(f.rcs)
    );
    assert_eq!(f.sender.conversation_redirect(f.rcs).unwrap(), None);
    assert_eq!(
        f.sender.reconcile_quick_reply(&input).unwrap(),
        Some(queued.clone())
    );
    assert_eq!(
        f.sender
            .reconcile_quick_reply(&QuickReplyInput {
                conversation_id: survivor,
                ..input.clone()
            })
            .unwrap(),
        Some(queued.clone())
    );
    assert_eq!(
        f.sender
            .reconcile_quick_reply(&QuickReplyInput {
                conversation_id: f.rcs,
                ..input.clone()
            })
            .unwrap(),
        Some(queued)
    );
    assert!(matches!(
        f.sender.reconcile_quick_reply(&QuickReplyInput {
            conversation_id: ConversationId::new(),
            ..input
        }),
        Err(Error::ExistingCommandConflict)
    ));
}

#[test]
fn duplicate_recipient_spellings_do_not_redirect() {
    let f = Fixture::new(true);
    assert_eq!(
        f.sender
            .resolve_send_conversation_for_route(
                f.sibling,
                &[PEER.into(), "202-555-0123".into()],
                &route(&f.gateway_config),
            )
            .unwrap(),
        f.sibling
    );
}

#[test]
fn resolved_eligibility_preserves_sibling_identity_and_handles_empty() {
    let f = Fixture::new(true);
    let projection = f
        .sender
        .resolved_rcs_eligibility_projection(f.sibling, f.gateway_config.device_id, 1_000)
        .unwrap()
        .unwrap();
    assert_eq!(projection.conversation_id, f.rcs);
    assert_eq!(projection.eligibility, RcsEligibility::Eligible);
    assert!(
        f.sender
            .resolved_rcs_eligibility_projection(
                ConversationId::new(),
                f.gateway_config.device_id,
                1_000,
            )
            .unwrap()
            .is_none()
    );
}

#[test]
fn mcp_receipt_records_the_resolved_conversation() {
    let f = Fixture::new(true);
    let result = f
        .sender
        .queue_mcp_command(McpCommand {
            grant_id: uuid::Uuid::new_v4(),
            tool: "send_message".into(),
            idempotency_key: "key".into(),
            conversation_id: f.sibling,
            recipients: vec![PEER.into()],
            body: "hello".into(),
            attachment_ids: vec![],
            route: route(&f.gateway_config),
            expected_transport: Transport::Sms,
            request_hash: vec![0; 32],
        })
        .unwrap();
    assert_eq!(result.conversation_id, f.rcs);
    assert_eq!(
        f.sender
            .message_by_id(result.message_id)
            .unwrap()
            .unwrap()
            .payload
            .record
            .conversation_id,
        f.rcs
    );
}

#[test]
fn text_reaction_is_queued_in_the_resolved_conversation() {
    let f = Fixture::new(true);
    let message = f.sender.messages(f.sibling).unwrap()[0]
        .payload
        .record
        .message_id;
    let before = f.sender.messages(f.rcs).unwrap().len();
    let result = f
        .sender
        .react_to_message(
            message,
            Some("👍".into()),
            true,
            Some(route(&f.gateway_config)),
        )
        .unwrap();
    assert!(result.accepted);
    assert_eq!(result.route, Some(ReactionRoute::Text));
    let messages = f.sender.messages(f.rcs).unwrap();
    assert_eq!(messages.len(), before + 1);
    assert!(messages.iter().any(|m| m.payload.body.contains("👍")));
}

#[test]
fn draft_reply_is_validated_before_cross_thread_redirection() {
    let f = Fixture::new(true);
    let target = f.sender.messages(f.sibling).unwrap()[0]
        .payload
        .record
        .message_id;
    let draft = f.draft(vec![]);
    let invalid = ComposeSendOptions {
        reply_to: Some(MessageId::new()),
        ..Default::default()
    };
    assert_invalid_request(f.sender.send_compose_draft_with_options(
        draft.draft_id,
        draft.revision,
        invalid,
    ));
    let queued = f
        .sender
        .send_compose_draft_with_options(
            draft.draft_id,
            draft.revision,
            ComposeSendOptions {
                reply_to: Some(target),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(queued.conversation_id, f.rcs);
    assert_eq!(
        f.sender
            .message_by_id(queued.message_id)
            .unwrap()
            .unwrap()
            .payload
            .reply_to,
        None
    );
}

#[test]
fn split_draft_parts_all_use_resolved_conversation() {
    let f = Fixture::new(true);
    let ids: Vec<_> = (0..2)
        .map(|index| {
            let path = f._dir.path().join(format!("image-{index}.png"));
            std::fs::write(&path, format!("image-{index}")).unwrap();
            let attachment = f
                .sender
                .prepare_attachment(&path, "image/png", "image.png")
                .unwrap();
            f.sender
                .mark_attachment_uploaded(
                    attachment.attachment_id,
                    &uuid::Uuid::new_v4().to_string(),
                )
                .unwrap();
            attachment.attachment_id
        })
        .collect();
    let draft = f.draft(ids.clone());
    let before = f.sender.messages(f.rcs).unwrap().len();
    let queued = f
        .sender
        .send_compose_draft_with_options(
            draft.draft_id,
            draft.revision,
            ComposeSendOptions {
                parts: Some(DraftSendParts {
                    caption: true,
                    image_groups: vec![vec![ids[0]], vec![ids[1]]],
                }),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(queued.conversation_id, f.rcs);
    let messages = f.sender.messages(f.rcs).unwrap();
    assert_eq!(messages.len(), before + 3);
    assert!(
        messages
            .iter()
            .filter(|m| m.payload.direction == Direction::Outgoing)
            .all(|m| m.payload.record.conversation_id == f.rcs)
    );
}

#[test]
fn accepted_snapshot_uses_resolved_conversation() {
    let f = Fixture::new(true);
    let draft = f.draft(vec![]);
    let push = f
        .sender
        .pending_draft_pushes()
        .unwrap()
        .into_iter()
        .find(|p| p.draft_id == draft.draft_id)
        .unwrap();
    f.sender
        .record_draft_push(
            push.draft_id,
            push.revision_id,
            DraftPushOutcome::Accepted {
                branch_id: uuid::Uuid::new_v4(),
                expires_at_ms: 1_000,
                conflict: false,
            },
        )
        .unwrap();
    let remote = f
        .sender
        .begin_draft_send_for_group_with_reply(draft.draft_id, draft.revision, None, None, None)
        .unwrap()
        .remote
        .unwrap();
    f.sender
        .send_compose_draft_accepted_with_parts(
            draft.draft_id,
            draft.revision,
            remote.command_id,
            None,
        )
        .unwrap();
    assert_eq!(
        f.sender.command_conversation_id(remote.command_id).unwrap(),
        Some(f.rcs)
    );
}

#[test]
fn unbootstrapped_sends_rebind_after_gateway_capture_unmerge() {
    for send_again in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new();
        let sender_config = config(&dir, "sender", &vault);
        let gateway_config = config(&dir, "gateway", &vault);
        let other_config = config(&dir, "other", &vault);
        let sender = unlocked(&sender_config, &vault);
        let gateway = unlocked(&gateway_config, &vault);
        let low: ConversationId = "00000000-0000-4000-8000-000000000001".parse().unwrap();
        let high: ConversationId = "ffffffff-ffff-4fff-8fff-ffffffffffff".parse().unwrap();
        for (id, row) in [(low, "low"), (high, "high")] {
            gateway
                .capture_incoming(IncomingSms {
                    conversation_id: Some(id),
                    sender_address: PEER.into(),
                    ..incoming(row, row)
                })
                .unwrap();
        }
        let mut server = Server::default();
        server.upload(&gateway);
        server.sync(&sender);
        while sender.converge_conversations(100).unwrap() {}
        while gateway.converge_conversations(100).unwrap() {}
        assert_eq!(sender.conversation_redirect(high).unwrap(), Some(low));
        assert_eq!(gateway.conversation_redirect(high).unwrap(), Some(low));

        let captured = gateway
            .capture_incoming_mms(IncomingMms {
                conversation_id: Some(high),
                sender_address: PEER.into(),
                body: "carrier mirror".into(),
                provider_message_id: Some("mirror".into()),
                imported: true,
                attachment_ids: vec![],
                recipients: vec![],
                subject: None,
            })
            .unwrap();
        let db = rusqlite::Connection::open(&gateway_config.database_path).unwrap();
        let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
        db.execute_batch(&format!("PRAGMA key = \"x'{key}'\";"))
            .unwrap();
        let sender_db = rusqlite::Connection::open(&sender_config.database_path).unwrap();
        sender_db
            .execute_batch(&format!("PRAGMA key = \"x'{key}'\";"))
            .unwrap();
        let desktop_index: String = sender_db
            .query_row(
                "SELECT conversation_id FROM addresses WHERE address=?",
                [PEER],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(desktop_index, low.to_string());
        let metadata_exists: bool = sender_db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM rcs_conversation_metadata WHERE conversation_id=?)",
                [low.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!metadata_exists);
        db.execute(
            "INSERT INTO rcs_mirror_ids(mirror_id,conversation_id,source,message_id,recorded_at_ms) VALUES('mirror',?,'capture',?,1)",
            rusqlite::params![high.to_string(), captured.message_id.to_string()],
        ).unwrap();
        while gateway.converge_conversations(100).unwrap() {}
        assert_eq!(gateway.conversation_redirect(high).unwrap(), None);
        db.execute(
            "INSERT OR REPLACE INTO addresses(address,conversation_id) VALUES(?,?)",
            rusqlite::params![PEER, high.to_string()],
        )
        .unwrap();
        assert_eq!(gateway.rcs_mapping(low).unwrap(), None);
        assert!(
            sender
                .rcs_eligibility_projection(low, gateway_config.device_id, 1_000)
                .unwrap()
                .is_none()
        );
        let queued = if send_again {
            let original = sender
                .queue_send(peer_sms(low, "retry"), route(&other_config))
                .unwrap();
            sender
                .send_again(original.message_id, route(&gateway_config))
                .unwrap()
        } else {
            let draft = sender.create_compose_draft(Some(low)).unwrap();
            let draft = sender
                .save_compose_draft(
                    draft.draft_id,
                    draft.revision,
                    ComposeDraftUpdate {
                        text: "hello".into(),
                        recipients: vec![PEER.into()],
                        attachment_ids: vec![],
                        route: Some(route(&gateway_config)),
                        group_name: None,
                    },
                )
                .unwrap();
            sender
                .send_compose_draft_with_options(draft.draft_id, draft.revision, Default::default())
                .unwrap()
        };
        assert_eq!(queued.conversation_id, low);
        server.upload(&sender);
        server.sync(&gateway);
        let (outcome, retired) = gateway
            .verify_rcs_send_mapping_with_retirement(&observation(), queued.command_id, 1_000)
            .unwrap();
        let RcsMappingOutcome::Mapped(mapping) = outcome else {
            panic!("unexpected mapping: {outcome:?}")
        };
        assert!(!retired);
        assert_eq!(mapping.conversation_id, low);
        assert_eq!(mapping.google_conversation_id, "conversation-local");
        assert_eq!(gateway.rcs_mapping(low).unwrap(), Some(mapping.clone()));
        assert_eq!(
            gateway
                .resolve_rcs_bootstrap_conversation(PEER, "conversation-local")
                .unwrap(),
            RcsBootstrapResolution::Resolved {
                conversation_id: low
            }
        );
        let indexed: String = db
            .query_row(
                "SELECT conversation_id FROM addresses WHERE address=?",
                [PEER],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexed, low.to_string());
        let guard: String = db
            .query_row(
                "SELECT v FROM metadata WHERE k=?",
                [format!("rcs_receive_guarded:{low}")],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(guard, mapping.mapping_revision.to_string());
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
            .unwrap();
        assert!(
            gateway
                .pending_native_rcs_commands()
                .unwrap()
                .iter()
                .any(|pending| pending.command_id == queued.command_id)
        );
        gateway
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: gateway_config.device_id,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: 1_000,
                    capability_revision: 2,
                    feature_bits: 1,
                    linked_since_ms: Some(1_000),
                },
                &[RcsEligibilityProjection {
                    conversation_id: low,
                    gateway_device_id: gateway_config.device_id,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 1,
                    observed_at_ms: 1_000,
                }],
                1_000,
            )
            .unwrap();
        server.upload(&gateway);
        server.sync(&sender);
        assert_eq!(
            sender
                .resolved_rcs_eligibility_projection(low, gateway_config.device_id, 1_000)
                .unwrap()
                .unwrap()
                .eligibility,
            RcsEligibility::Eligible
        );
        assert_eq!(
            sender
                .resolve_send_conversation_for_route(low, &[PEER.into()], &route(&gateway_config))
                .unwrap(),
            low
        );
    }
}

#[test]
fn nationally_anchored_thread_routes_sends_and_keeps_national_recipient_refusal() {
    // Part 1: mapped nationally-anchored thread routes compose drafts and updates receive guard on send.
    {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new();
        let sender_config = config(&dir, "sender", &vault);
        let gateway_config = config(&dir, "gateway", &vault);
        let sender = unlocked(&sender_config, &vault);
        let gateway = unlocked(&gateway_config, &vault);

        gateway
            .capture_contact_book(
                &serde_json::json!({
                    "schema_version": 1,
                    "book": {
                        "id": "book-US",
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
        let nat_thread = gateway
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "2025550123".into(),
                body: "national".into(),
                provider_message_id: Some("national-row".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        gateway
            .record_rcs_link_lifecycle(RcsCapabilityState::Linked, true, true, true, 1_000, 1_000)
            .unwrap();
        let RcsMappingOutcome::Mapped(mapping) =
            gateway.verify_rcs_mapping(&observation(), 1_000).unwrap()
        else {
            panic!("expected nationally-anchored thread to map");
        };
        assert_eq!(mapping.conversation_id, nat_thread);
        gateway
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: gateway_config.device_id,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: 1_000,
                    capability_revision: 2,
                    feature_bits: 1,
                    linked_since_ms: Some(1_000),
                },
                &[RcsEligibilityProjection {
                    conversation_id: nat_thread,
                    gateway_device_id: gateway_config.device_id,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 1,
                    observed_at_ms: 1_000,
                }],
                1_000,
            )
            .unwrap();

        let mut server = Server::default();
        server.upload(&gateway);
        server.sync(&sender);

        let draft = sender
            .save_new_compose_draft(ComposeDraftUpdate {
                text: "orphan-to-national".into(),
                recipients: vec![PEER.into()],
                attachment_ids: vec![],
                route: Some(route(&gateway_config)),
                group_name: None,
            })
            .unwrap();
        let queued = sender
            .send_compose_draft_with_options(draft.draft_id, draft.revision, Default::default())
            .unwrap();
        assert_eq!(queued.conversation_id, nat_thread);

        server.upload(&sender);
        server.sync(&gateway);
        let mut send_obs = observation();
        send_obs.mapping_revision = 2;
        let (outcome, retired) = gateway
            .verify_rcs_send_mapping_with_retirement(&send_obs, queued.command_id, 1_000)
            .unwrap();
        assert!(!retired);
        assert!(
            matches!(outcome, RcsMappingOutcome::Mapped(ref m) if m.conversation_id == nat_thread),
            "{outcome:?}"
        );

        let db = rusqlite::Connection::open(&gateway_config.database_path).unwrap();
        let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
        db.execute_batch(&format!("PRAGMA key = \"x'{key}'\";"))
            .unwrap();
        let guard: String = db
            .query_row(
                "SELECT v FROM metadata WHERE k=?",
                [format!("rcs_receive_guarded:{nat_thread}")],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(guard, "2");
    }

    // Part 2: unbootstrapped command queued with national recipient "2025550123" still refuses with RecipientMismatch.
    {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::new();
        let sender_config = config(&dir, "sender-raw", &vault);
        let gateway_config = config(&dir, "gateway-raw", &vault);
        let sender = unlocked(&sender_config, &vault);
        let gateway = unlocked(&gateway_config, &vault);

        gateway
            .capture_contact_book(
                &serde_json::json!({
                    "schema_version": 1,
                    "book": {
                        "id": "book-US",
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
        let nat_thread = gateway
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "2025550123".into(),
                body: "national".into(),
                provider_message_id: Some("national-row".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;

        let queued = sender
            .queue_send(
                OutgoingSms {
                    conversation_id: nat_thread,
                    recipients: vec!["2025550123".into()],
                    body: "national-recipient".into(),
                },
                GatewayRoute::RcsLink {
                    gateway_device_id: gateway_config.device_id,
                },
            )
            .unwrap();

        let mut server = Server::default();
        server.upload(&sender);
        server.sync(&gateway);

        assert_eq!(
            gateway
                .verify_rcs_send_mapping_with_retirement(&observation(), queued.command_id, 1_000)
                .unwrap(),
            (
                RcsMappingOutcome::Refused(RcsMappingRefusal::RecipientMismatch),
                false
            )
        );
    }
}
