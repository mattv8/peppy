use super::*;
use peppy_client_core::{
    AttachmentId, ConversationId, DeviceId, DraftId, MessageId, MessagePayload, MessageRecord,
    SourceSequence,
};
use serde_json::json;

#[test]
fn draft_json_goldens() {
    let conflict = DraftConflictView {
        branch_id: "branch".into(),
        text: "other".into(),
        attachment_ids: vec!["attachment".into()],
        recipient_ids: vec!["recipient".into()],
        gateway_id: Some("gateway".into()),
        sim_id: Some("sim".into()),
    };
    let draft = DraftView {
        id: "draft".into(),
        conversation_id: "conversation".into(),
        text: "hello".into(),
        recipient_ids: vec!["recipient".into()],
        attachment_ids: vec!["attachment".into()],
        attachments: Some(vec![AttachmentView {
            id: "attachment".into(),
            name: "photo".into(),
            media_type: "image/png".into(),
            byte_size: 5,
            state: AttachmentStateDto::Ready,
            error: None,
            preview_url: None,
            transfer: None,
            retryable: None,
            media_hold: None,
            media_meta: None,
            remote_state: None,
            local_available: None,
            draft_state: Some(DraftAttachmentState::Local),
            index: None,
            rcs_state: None,
            rcs_send_status: None,
        }]),
        gateway_id: Some("gateway".into()),
        sim_id: Some("sim".into()),
        revision: "42".into(),
        group_name: Some("group".into()),
        sync: Some(DraftSyncView {
            state: DraftSyncStateView::Synced,
            expires_at: Some("2030-01-01T00:00:00Z".into()),
            conflicts: vec![conflict],
            notice: Some(DraftNoticeView::KeptAfterSent),
            send_requires_connection: true,
        }),
    };
    assert_eq!(
        serde_json::to_string(&draft).unwrap(),
        r#"{"id":"draft","conversationId":"conversation","text":"hello","recipientIds":["recipient"],"attachmentIds":["attachment"],"attachments":[{"id":"attachment","name":"photo","mediaType":"image/png","byteSize":5,"state":"ready","draftState":"local"}],"gatewayId":"gateway","simId":"sim","revision":"42","groupName":"group","sync":{"state":"synced","expiresAt":"2030-01-01T00:00:00Z","conflicts":[{"branchId":"branch","text":"other","attachmentIds":["attachment"],"recipientIds":["recipient"],"gatewayId":"gateway","simId":"sim"}],"notice":"kept-after-sent","sendRequiresConnection":true}}"#
    );
    let minimal = DraftView {
        id: "draft".into(),
        conversation_id: "conversation".into(),
        text: String::new(),
        recipient_ids: vec![],
        attachment_ids: vec![],
        attachments: None,
        gateway_id: None,
        sim_id: None,
        revision: "0".into(),
        group_name: None,
        sync: Some(DraftSyncView {
            state: DraftSyncStateView::LocalOnly,
            expires_at: None,
            conflicts: vec![],
            notice: None,
            send_requires_connection: false,
        }),
    };
    assert_eq!(
        serde_json::to_string(&minimal).unwrap(),
        r#"{"id":"draft","conversationId":"conversation","text":"","recipientIds":[],"attachmentIds":[],"revision":"0","sync":{"state":"local-only","expiresAt":null,"conflicts":[],"notice":null,"sendRequiresConnection":false}}"#
    );
    let without_sync = DraftView {
        sync: None,
        ..minimal
    };
    assert_eq!(
        serde_json::to_string(&without_sync).unwrap(),
        r#"{"id":"draft","conversationId":"conversation","text":"","recipientIds":[],"attachmentIds":[],"revision":"0"}"#
    );
    let conflict = DraftConflictView {
        branch_id: "branch".into(),
        text: String::new(),
        attachment_ids: vec![],
        recipient_ids: vec![],
        gateway_id: None,
        sim_id: None,
    };
    assert_eq!(
        serde_json::to_string(&conflict).unwrap(),
        r#"{"branchId":"branch","text":"","attachmentIds":[],"recipientIds":[]}"#
    );
}

#[test]
fn draft_sync_string_goldens() {
    for (state, expected) in [
        (DraftSyncStateView::LocalOnly, "local-only"),
        (DraftSyncStateView::SavedLocal, "saved-local"),
        (DraftSyncStateView::Syncing, "syncing"),
        (DraftSyncStateView::Synced, "synced"),
        (DraftSyncStateView::Paused, "paused"),
        (DraftSyncStateView::Failed, "failed"),
    ] {
        let sync = DraftSyncView {
            state,
            expires_at: None,
            conflicts: vec![],
            notice: None,
            send_requires_connection: false,
        };
        assert_eq!(
            serde_json::to_string(&sync).unwrap(),
            format!(
                r#"{{"state":"{expected}","expiresAt":null,"conflicts":[],"notice":null,"sendRequiresConnection":false}}"#
            )
        );
    }
    for (notice, expected) in [
        (
            DraftNoticeView::RestoredAfterExpiry,
            "restored-after-expiry",
        ),
        (DraftNoticeView::KeptAfterSent, "kept-after-sent"),
        (
            DraftNoticeView::UpdatedFromOtherDevice,
            "updated-from-other-device",
        ),
    ] {
        let sync = DraftSyncView {
            state: DraftSyncStateView::Synced,
            expires_at: None,
            conflicts: vec![],
            notice: Some(notice),
            send_requires_connection: false,
        };
        assert_eq!(
            serde_json::to_string(&sync).unwrap(),
            format!(
                r#"{{"state":"synced","expiresAt":null,"conflicts":[],"notice":"{expected}","sendRequiresConnection":false}}"#
            )
        );
    }
}

#[test]
fn draft_conversion_keeps_camel_case_omissions_and_decimal_revision() {
    let draft = ComposeDraft {
        draft_id: DraftId::new(),
        conversation_id: ConversationId::new(),
        text: "Hello".into(),
        recipients: vec!["+15555550123".into()],
        attachment_ids: vec![AttachmentId::new()],
        route: None,
        revision: 18_446_744_073_709_551_615,
        group_name: None,
    };

    let value = serde_json::to_value(draft_view(&draft)).unwrap();

    assert_eq!(value["text"], "Hello");
    assert_eq!(value["recipientIds"], json!(["+15555550123"]));
    assert_eq!(value["revision"], "18446744073709551615");
    assert!(value.get("conversation_id").is_none());
    assert!(value.get("gatewayId").is_none());
    assert!(value.get("simId").is_none());
}

#[test]
fn conversation_view_serializes_its_durable_conversation_state() {
    let view = ConversationView {
        source: None,
        id: "conversation".into(),
        name: "Conversation".into(),
        nickname: None,
        preview: "Preview".into(),
        unread: 0,
        messages: vec![],
        has_older_messages: None,
        participants: None,
        recipientless_draft: false,
        draft_only: false,
        compose_intent: false,
        pinned: true,
        folder: ConversationFolder::Archived,
        folder_reason: Some(ConversationFolderReason::Marked),
        unblock: Some(SenderUnblockStatus::Failed),
        can_unblock: true,
        rcs_encryption: Some(true),
        rcs_history_gap: true,
        group: None,
        reaction_support: Some(reactions::ReactionSupportDto::Native),
        reaction_gateway_id: Some("gateway".into()),
    };

    let value = serde_json::to_value(view).unwrap();
    assert!(value.get("group").is_none());
    assert_eq!(value["pinned"], true);
    assert_eq!(value["folder"], "archived");
    assert_eq!(value["folderReason"], "marked");
    assert_eq!(value["unblock"], "failed");
    assert_eq!(value["canUnblock"], true);
    assert_eq!(value["rcsEncryption"], true);
    assert_eq!(value["rcsHistoryGap"], true);
    let serialized = value.to_string();
    for forbidden in ["google", "cursor", "detector", "provider", "tmp"] {
        assert!(!serialized.contains(forbidden));
    }
}

#[test]
fn media_page_projections_preserve_sender_timestamp_and_order() {
    use peppy_client_core::{ClientConfig, DatabaseKey, MediaCursor, MediaPageItem};
    let dir = tempfile::tempdir().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: dir.path().join("media.db"),
            vault_id: peppy_client_core::VaultId::new(),
            device_id: DeviceId::new(),
        },
        DatabaseKey::new(&[9; 32]).unwrap(),
    )
    .unwrap();
    let make_item = |direction, timestamp| {
        let mut message = message_with_body(direction, "image").payload;
        message.sent_at_ms = timestamp;
        message.sender_address = Some("+15555550100".into());
        MediaPageItem {
            cursor: MediaCursor {
                sort_at_ms: 3,
                local_order: 4,
                message_id: message.record.message_id,
                attachment_position: 0,
            },
            message,
            attachment: AttachmentInfo {
                attachment_id: AttachmentId::new(),
                media_type: "image/png".into(),
                display_name: "photo.png".into(),
                plaintext_bytes: 42,
                ciphertext_bytes: 99,
                ciphertext_sha256: "private".into(),
                state: AttachmentState::PendingDownload,
            },
            media_meta: None,
        }
    };
    let incoming = make_item(Direction::Incoming, Some(12));
    let outgoing = make_item(Direction::Outgoing, None);
    let zero = make_item(Direction::Incoming, Some(0));
    let negative = make_item(Direction::Outgoing, Some(-1));
    let page = MediaPage {
        items: vec![
            incoming.clone(),
            outgoing.clone(),
            zero.clone(),
            negative.clone(),
        ],
        next_cursor: Some(incoming.cursor.clone()),
    };
    let normal = serde_json::to_value(media_page_view(page.clone())).unwrap();
    let status =
        serde_json::to_value(media_page_view_with_media_status(&client, page).unwrap()).unwrap();
    assert_eq!(normal, status);
    assert_eq!(normal["items"][0]["senderAddress"], "+15555550100");
    assert_eq!(normal["items"][0]["timestamp"], "12");
    for index in 1..4 {
        assert_eq!(normal["items"][index]["timestamp"], "");
    }
    assert!(normal["items"][1].get("senderAddress").is_none());
    assert!(normal["items"][0].get("mediaMeta").is_none());
    let around = MediaPageAround {
        target: incoming,
        newer: vec![outgoing, zero],
        older: vec![negative],
        newer_cursor: None,
        older_cursor: None,
    };
    let normal_around = serde_json::to_value(media_page_around_view(around.clone())).unwrap();
    let status_around =
        serde_json::to_value(media_page_around_view_with_media_status(&client, around).unwrap())
            .unwrap();
    assert_eq!(normal_around, status_around);
    assert_eq!(normal_around["target"], normal["items"][0]);
    assert_eq!(normal_around["newer"][0], normal["items"][1]);
    assert_eq!(normal_around["newer"][1], normal["items"][2]);
    assert_eq!(normal_around["older"][0], normal["items"][3]);

    let db = rusqlite::Connection::open(dir.path().join("media.db")).unwrap();
    db.execute_batch(
        "PRAGMA key = \"x'0909090909090909090909090909090909090909090909090909090909090909'\";\
             DROP TABLE mms_deferred_originals;",
    )
    .unwrap();
    let item = make_item(Direction::Incoming, None);
    assert!(matches!(
        media_page_view_with_media_status(
            &client,
            MediaPage {
                items: vec![item.clone()],
                next_cursor: None,
            }
        ),
        Err(Error::Database)
    ));
    assert!(matches!(
        media_page_around_view_with_media_status(
            &client,
            MediaPageAround {
                target: item,
                newer: vec![],
                older: vec![],
                newer_cursor: None,
                older_cursor: None,
            }
        ),
        Err(Error::Database)
    ));
}

#[test]
fn attachment_conversion_exposes_only_sanitized_display_fields() {
    let attachment = AttachmentInfo {
        attachment_id: AttachmentId::new(),
        media_type: "image/png".into(),
        display_name: "photo.png".into(),
        plaintext_bytes: 42,
        ciphertext_bytes: 99,
        ciphertext_sha256: "sensitive-ciphertext-digest".into(),
        state: AttachmentState::PendingUpload,
    };

    let value = serde_json::to_value(attachment_view(&attachment, None, None)).unwrap();

    assert_eq!(value["mediaType"], "image/png");
    assert_eq!(value["byteSize"], 42);
    assert_eq!(value["state"], "uploading");
    assert_eq!(value["transfer"], "upload");
    for forbidden in ["ciphertextBytes", "ciphertextSha256", "path", "key"] {
        assert!(value.get(forbidden).is_none(), "serialized {forbidden}");
    }
}

#[test]
fn attachment_availability_serializes_typed_optional_camel_case_fields() {
    let attachment = AttachmentInfo {
        attachment_id: AttachmentId::new(),
        media_type: "image/png".into(),
        display_name: "photo.png".into(),
        plaintext_bytes: 42,
        ciphertext_bytes: 99,
        ciphertext_sha256: "sensitive-ciphertext-digest".into(),
        state: AttachmentState::Available,
    };
    let mut view = attachment_view(&attachment, None, None);
    let absent = serde_json::to_value(&view).unwrap();
    assert!(absent.get("remoteState").is_none());
    assert!(absent.get("localAvailable").is_none());

    view.remote_state = Some(RemoteAttachmentStateDto::RemovedByStoragePolicy);
    view.local_available = Some(true);
    let available = serde_json::to_value(view).unwrap();
    assert_eq!(available["remoteState"], "removed_by_storage_policy");
    assert_eq!(available["localAvailable"], true);
}

#[test]
fn attachment_conversion_exposes_only_sanitized_deferred_hold_states() {
    let attachment = AttachmentInfo {
        attachment_id: AttachmentId::new(),
        media_type: "image/png".into(),
        display_name: "photo.png".into(),
        plaintext_bytes: 42,
        ciphertext_bytes: 99,
        ciphertext_sha256: "sensitive-ciphertext-digest".into(),
        state: AttachmentState::PendingUpload,
    };

    let held = serde_json::to_value(attachment_view_with_media_status(
        &attachment,
        None,
        None,
        Some(DeferredMediaStatus::Held),
    ))
    .unwrap();
    let requested = serde_json::to_value(attachment_view_with_media_status(
        &attachment,
        None,
        None,
        Some(DeferredMediaStatus::UploadQueued),
    ))
    .unwrap();
    let available = serde_json::to_value(attachment_view_with_media_status(
        &attachment,
        None,
        None,
        Some(DeferredMediaStatus::Available),
    ))
    .unwrap();

    assert_eq!(held["mediaHold"], "held");
    assert_eq!(requested["mediaHold"], "requested");
    assert!(available.get("mediaHold").is_none());
    assert!(held.get("selection").is_none());
    let failed_lookup = serde_json::to_value(snapshot_attachment_view(
        &attachment,
        None,
        Err(Error::Database),
    ))
    .unwrap();
    assert_eq!(failed_lookup["state"], "failed");
    assert_eq!(failed_lookup["retryable"], false);
    assert!(
        failed_lookup.get("mediaHold").is_none(),
        "a failed lookup must not offer an unknown deferred-media request"
    );
    assert!(failed_lookup.get("previewUrl").is_none());
}

#[test]
fn status_labels_remain_bridge_compatible() {
    assert_eq!(
        send_state_label(SendState::QueuedLocal),
        MessageStatus::QueuedLocal
    );
    assert_eq!(
        send_state_label(SendState::Delivered),
        MessageStatus::DeliveryConfirmed
    );
    assert_eq!(
        send_state_label(SendState::OutcomeUnknown),
        MessageStatus::Unknown
    );
    assert_eq!(
        attachment_state_label(AttachmentState::PendingDownload),
        AttachmentStateDto::Pending
    );
    assert_eq!(
        attachment_state_label(AttachmentState::Available),
        AttachmentStateDto::Ready
    );
}

#[test]
fn group_refusals_map_to_the_message_hint_the_composer_reads() {
    let mut message = message_with_body(Direction::Outgoing, "hello");
    message.send_refusal = Some(SendRefusalReason::MembersChanged);
    assert_eq!(
        message_view(&message, vec![]).group_hint,
        Some(GroupHint::MembersChanged)
    );
    message.send_refusal = Some(SendRefusalReason::CreateUnconfirmed);
    assert_eq!(
        message_view(&message, vec![]).group_hint,
        Some(GroupHint::CreateUnknown)
    );
    message.send_refusal = Some(SendRefusalReason::UpdateRequired);
    assert_eq!(
        message_view(&message, vec![]).group_hint,
        Some(GroupHint::UpdateRequired)
    );
    message.send_refusal = Some(SendRefusalReason::Withdrawn);
    assert_eq!(
        message_view(&message, vec![]).group_hint,
        Some(GroupHint::Withdrawn)
    );
    message.send_refusal = Some(SendRefusalReason::CreateNotRcs);
    assert_eq!(
        message_view(&message, vec![]).group_hint,
        Some(GroupHint::CreateNotRcs)
    );
    message.send_refusal = None;
    let json = serde_json::to_value(message_view(&message, vec![])).unwrap();
    assert!(json.get("groupHint").is_none());
}

#[test]
fn ordering_time_is_only_exposed_without_a_positive_sent_time() {
    let mut message = message_with_body(Direction::Outgoing, "hello");
    for (sent, ordered, expected) in [
        (None, Some(1_700_000_000_000), Some("1700000000000")),
        (Some(0), Some(42), Some("42")),
        (Some(-1), Some(42), Some("42")),
        (Some(1), Some(42), None),
        (None, None, None),
        (None, Some(0), None),
        (None, Some(-1), None),
    ] {
        message.payload.sent_at_ms = sent;
        message.payload.ordered_at_ms = ordered;
        let view = message_view(&message, vec![]);
        assert_eq!(view.ordered_at.as_deref(), expected);
        let json = serde_json::to_value(view).unwrap();
        assert_eq!(json.get("orderedAt").and_then(|v| v.as_str()), expected);
    }
}

#[test]
fn message_status_time_serializes_as_optional_decimal_milliseconds() {
    let message = Message {
        payload: MessagePayload {
            reply_to: None,
            record: MessageRecord {
                message_id: MessageId::new(),
                conversation_id: ConversationId::new(),
                source_sequence: SourceSequence(1),
                attachments: vec![],
            },
            source_device_id: DeviceId::new(),
            provider_message_id: None,
            sender_address: None,
            recipients: vec![],
            subject: None,
            body: "Hello".into(),
            transport: Transport::Sms,
            direction: Direction::Outgoing,
            rcs_capture: false,
            imported: false,
            sent_at_ms: Some(2),
            ordered_at_ms: None,
            mms_context: None,
        },
        seen: true,
        send_state: Some(SendState::Sent),
        status_at_ms: Some(1_725_363_180_000),
        send_refusal: None,
        target_gateway_id: None,
        send_cancel_requested: false,
        sent_again_message_id: None,
        sent_again_conversation_id: None,
        send_route: None,
        reactions: Vec::new(),
        own_reaction_request: None,
        reactable: None,
    };

    let view = message_view(&message, vec![]);
    let with_status_time = serde_json::to_value(&view).unwrap();
    assert_eq!(with_status_time["statusAt"], "1725363180000");

    let without_status_time = MessageView {
        network: None,
        network_placeholder: None,
        status_at: None,
        ..view
    };
    assert!(
        serde_json::to_value(without_status_time)
            .unwrap()
            .get("statusAt")
            .is_none()
    );
}

fn message_with_body(direction: Direction, body: &str) -> Message {
    Message {
        payload: MessagePayload {
            reply_to: None,
            record: MessageRecord {
                message_id: MessageId::new(),
                conversation_id: ConversationId::new(),
                source_sequence: SourceSequence(1),
                attachments: vec![],
            },
            source_device_id: DeviceId::new(),
            provider_message_id: None,
            sender_address: None,
            recipients: vec![],
            subject: None,
            body: body.into(),
            transport: Transport::Sms,
            direction,
            rcs_capture: false,
            imported: false,
            sent_at_ms: Some(2),
            ordered_at_ms: None,
            mms_context: None,
        },
        seen: false,
        send_state: None,
        status_at_ms: None,
        send_refusal: None,
        target_gateway_id: None,
        send_cancel_requested: false,
        sent_again_message_id: None,
        sent_again_conversation_id: None,
        send_route: None,
        reactions: Vec::new(),
        own_reaction_request: None,
        reactable: None,
    }
}

#[test]
fn one_time_code_is_offered_only_for_incoming_messages() {
    let body = "Your verification code is 482913.";
    let incoming = message_view(&message_with_body(Direction::Incoming, body), vec![]);
    assert_eq!(incoming.one_time_code.as_deref(), Some("482913"));
    assert_eq!(
        serde_json::to_value(&incoming).unwrap()["oneTimeCode"],
        "482913"
    );

    let outgoing = message_view(&message_with_body(Direction::Outgoing, body), vec![]);
    assert_eq!(outgoing.one_time_code, None);
    assert!(
        serde_json::to_value(&outgoing)
            .unwrap()
            .get("oneTimeCode")
            .is_none()
    );
}

#[test]
fn notification_preferences_match_the_existing_json_contract() {
    assert_eq!(
        serde_json::to_value(NotificationPreferences::default()).unwrap(),
        json!({
            "messageBanners": true,
            "mirroredBanners": true,
            "preview": "full",
            "muteWithHeads": true,
            "showSource": false,
        })
    );
}

#[test]
fn legacy_notification_preferences_default_mute_with_heads_on() {
    let parsed: NotificationPreferences = serde_json::from_value(json!({
        "messageBanners": true,
        "mirroredBanners": false,
        "preview": "hidden",
    }))
    .unwrap();

    assert!(parsed.mute_with_heads);
    assert!(!parsed.show_source);
    assert!(!parsed.mirrored_banners);
    assert_eq!(parsed.preview, Preview::Hidden);
}

#[test]
fn legacy_gateway_cache_defaults_new_presence_fields_to_unknown() {
    let gateway: GatewayView = serde_json::from_value(json!({
        "id": "gateway", "name": "Phone", "simId": "sim", "online": true,
        "simulated": false, "supportsSms": true, "supportsMms": false,
    }))
    .unwrap();

    assert_eq!(gateway.availability, GatewayAvailability::Unknown);
    assert!(!gateway.wake_route);
    assert!(gateway.presence.is_none());
    assert_eq!(
        serde_json::to_value(GatewayPresence {
            state: GatewayPresenceState::Seen,
            last_seen_age_seconds: None,
        })
        .unwrap(),
        json!({"state": "seen", "last_seen_age_seconds": null})
    );
}
