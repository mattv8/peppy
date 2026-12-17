use super::*;
use serde_json::{Value, json};

fn wire<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

fn with_field(mut value: Value, key: &str, field: Value) -> Value {
    value[key] = field;
    value
}

fn minimal_attachment_json() -> Value {
    json!({
        "id": "attachment-1",
        "name": "photo.jpg",
        "mediaType": "image/jpeg",
        "byteSize": 42,
        "state": "pending"
    })
}

fn attachment(state: AttachmentStateDto) -> AttachmentView {
    AttachmentView {
        id: "attachment-1".into(),
        name: "photo.jpg".into(),
        media_type: "image/jpeg".into(),
        byte_size: 42,
        state,
        error: None,
        preview_url: None,
        transfer: None,
        retryable: None,
        media_hold: None,
        media_meta: None,
        remote_state: None,
        local_available: None,
        draft_state: None,
        index: None,
        rcs_state: None,
        rcs_send_status: None,
    }
}

fn minimal_message_json() -> Value {
    json!({
        "id": "message-1",
        "revision": "7",
        "sender": "other",
        "body": "",
        "timestamp": "",
        "attachments": []
    })
}

fn message(sender: MessageSender) -> MessageView {
    MessageView {
        network: None,
        network_placeholder: None,
        id: "message-1".into(),
        revision: "7".into(),
        sender,
        sender_address: None,
        sender_name: None,
        body: String::new(),
        one_time_code: None,
        timestamp: String::new(),
        ordered_at: None,
        status: None,
        status_at: None,
        time_fallback: None,
        group_hint: None,
        attachments: vec![],
        transport: None,
        subject: None,
        participants: None,
        rcs_reported: false,
        send_cancellation: None,
        send_recovery: None,
        sent_again: None,
        reactions: None,
        own_reaction_request: None,
        reactable: None,
        reply_to: None,
    }
}

#[test]
fn time_fallback_json_adds_only_time_fallback() {
    for (kind, label) in [
        (MessageTimeFallbackKind::Sent, "sent"),
        (MessageTimeFallbackKind::Delivered, "delivered"),
        (
            MessageTimeFallbackKind::ReceivedByPhone,
            "received-by-phone",
        ),
    ] {
        let mut view = message(MessageSender::Other);
        view.time_fallback = Some(MessageTimeFallbackView {
            at: "1000".into(),
            kind,
        });
        assert_eq!(
            wire(&view),
            with_field(
                minimal_message_json(),
                "timeFallback",
                json!({"at": "1000", "kind": label})
            )
        );
    }
}

#[test]
fn attachment_json_is_unchanged() {
    assert_eq!(
        wire(&attachment(AttachmentStateDto::Pending)),
        minimal_attachment_json()
    );

    let full = AttachmentView {
        error: Some("Upload failed".into()),
        preview_url: Some("data:image/png;base64,AAAA".into()),
        transfer: Some(AttachmentTransfer::Upload),
        retryable: Some(true),
        media_hold: Some(MediaHold::Held),
        media_meta: Some(Box::new(MediaMetadataView {
            width: Some(640),
            height: Some(480),
            duration_ms: Some("1500".into()),
            thumbnail: Some(attachment(AttachmentStateDto::Ready)),
            preview_unavailable: None,
        })),
        remote_state: Some(RemoteAttachmentStateDto::RemovedByStoragePolicy),
        local_available: Some(false),
        draft_state: Some(DraftAttachmentState::UploadFailed),
        index: Some(2),
        rcs_state: Some(RcsAttachmentState::TooLarge),
        rcs_send_status: Some(RcsSendStatus::SendFailed),
        ..attachment(AttachmentStateDto::Uploading)
    };
    assert_eq!(
        wire(&full),
        json!({
            "id": "attachment-1",
            "name": "photo.jpg",
            "mediaType": "image/jpeg",
            "byteSize": 42,
            "state": "uploading",
            "error": "Upload failed",
            "previewUrl": "data:image/png;base64,AAAA",
            "transfer": "upload",
            "retryable": true,
            "mediaHold": "held",
            "mediaMeta": {
                "width": 640,
                "height": 480,
                "durationMs": "1500",
                "thumbnail": {
                    "id": "attachment-1",
                    "name": "photo.jpg",
                    "mediaType": "image/jpeg",
                    "byteSize": 42,
                    "state": "ready"
                }
            },
            "remoteState": "removed_by_storage_policy",
            "localAvailable": false,
            "draftState": "upload-failed",
            "index": 2,
            "rcsState": "too_large",
            "rcsSendStatus": "send_failed"
        })
    );
}

#[test]
fn attachment_union_values_are_unchanged() {
    for (state, wire_value) in [
        (AttachmentStateDto::Pending, "pending"),
        (AttachmentStateDto::Uploading, "uploading"),
        (AttachmentStateDto::Failed, "failed"),
        (AttachmentStateDto::Ready, "ready"),
    ] {
        assert_eq!(
            wire(&attachment(state)),
            with_field(minimal_attachment_json(), "state", json!(wire_value))
        );
    }
    for (transfer, wire_value) in [
        (AttachmentTransfer::Upload, "upload"),
        (AttachmentTransfer::Download, "download"),
    ] {
        let view = AttachmentView {
            transfer: Some(transfer),
            ..attachment(AttachmentStateDto::Pending)
        };
        assert_eq!(
            wire(&view),
            with_field(minimal_attachment_json(), "transfer", json!(wire_value))
        );
    }
    for (hold, wire_value) in [
        (MediaHold::Held, "held"),
        (MediaHold::Requested, "requested"),
    ] {
        let view = AttachmentView {
            media_hold: Some(hold),
            ..attachment(AttachmentStateDto::Pending)
        };
        assert_eq!(
            wire(&view),
            with_field(minimal_attachment_json(), "mediaHold", json!(wire_value))
        );
    }
    for (draft_state, wire_value) in [
        (DraftAttachmentState::Saving, "saving"),
        (DraftAttachmentState::Local, "local"),
        (DraftAttachmentState::Waiting, "waiting"),
        (DraftAttachmentState::Uploading, "uploading"),
        (DraftAttachmentState::Uploaded, "uploaded"),
        (DraftAttachmentState::UploadFailed, "upload-failed"),
        (DraftAttachmentState::Downloading, "downloading"),
        (DraftAttachmentState::DownloadFailed, "download-failed"),
        (DraftAttachmentState::Unavailable, "unavailable"),
    ] {
        let view = AttachmentView {
            draft_state: Some(draft_state),
            ..attachment(AttachmentStateDto::Pending)
        };
        assert_eq!(
            wire(&view),
            with_field(minimal_attachment_json(), "draftState", json!(wire_value))
        );
    }
    for (rcs_state, wire_value) in [
        (RcsAttachmentState::Downloading, "downloading"),
        (RcsAttachmentState::Stored, "stored"),
        (RcsAttachmentState::TooLarge, "too_large"),
        (RcsAttachmentState::QuotaFull, "quota_full"),
        (RcsAttachmentState::Failed, "failed"),
        (RcsAttachmentState::Expired, "expired"),
    ] {
        let view = AttachmentView {
            rcs_state: Some(rcs_state),
            ..attachment(AttachmentStateDto::Pending)
        };
        assert_eq!(
            wire(&view),
            with_field(minimal_attachment_json(), "rcsState", json!(wire_value))
        );
    }
    for (rcs_send_status, wire_value) in [
        (RcsSendStatus::Sending, "sending"),
        (RcsSendStatus::Sent, "sent"),
        (RcsSendStatus::NotSent, "not_sent"),
        (RcsSendStatus::SendFailed, "send_failed"),
        (RcsSendStatus::OutcomeUnknown, "outcome_unknown"),
        (RcsSendStatus::MembersChanged, "members_changed"),
    ] {
        let view = AttachmentView {
            rcs_send_status: Some(rcs_send_status),
            ..attachment(AttachmentStateDto::Pending)
        };
        assert_eq!(
            wire(&view),
            with_field(
                minimal_attachment_json(),
                "rcsSendStatus",
                json!(wire_value)
            )
        );
    }
    for (remote, wire_value) in [
        (RemoteAttachmentStateDto::Available, "available"),
        (
            RemoteAttachmentStateDto::RemovedByStoragePolicy,
            "removed_by_storage_policy",
        ),
    ] {
        let view = AttachmentView {
            remote_state: Some(remote),
            ..attachment(AttachmentStateDto::Pending)
        };
        assert_eq!(
            wire(&view),
            with_field(minimal_attachment_json(), "remoteState", json!(wire_value))
        );
    }
}

#[test]
fn media_metadata_json_is_unchanged() {
    assert_eq!(
        wire(&MediaMetadataView {
            width: None,
            height: None,
            duration_ms: None,
            thumbnail: None,
            preview_unavailable: None,
        }),
        json!({})
    );
    assert_eq!(
        wire(&MediaMetadataView {
            width: None,
            height: None,
            duration_ms: None,
            thumbnail: None,
            preview_unavailable: Some(MediaPreviewUnavailable::ThumbnailUnavailable),
        }),
        json!({"previewUnavailable": "thumbnail_unavailable"})
    );
}

#[test]
fn send_cancellation_json_is_unchanged() {
    for (state, wire_value) in [
        (SendCancellationStateDto::None, "none"),
        (SendCancellationStateDto::Requested, "requested"),
        (SendCancellationStateDto::Confirmed, "confirmed"),
        (SendCancellationStateDto::TooLate, "too-late"),
        (SendCancellationStateDto::Unknown, "unknown"),
    ] {
        let view = SendCancellationView {
            state,
            can_cancel: true,
            requires_gateway_update: false,
        };
        assert_eq!(
            wire(&view),
            json!({"state": wire_value, "canCancel": true, "requiresGatewayUpdate": false})
        );
    }
}

#[test]
fn send_recovery_json_is_unchanged() {
    for (kind, wire_value) in [
        (SendRecoveryKind::NotSent, "not-sent"),
        (SendRecoveryKind::UnconfirmedRemoved, "unconfirmed-removed"),
        (
            SendRecoveryKind::UnconfirmedRemovedCancel,
            "unconfirmed-removed-cancel",
        ),
    ] {
        let view = SendRecoveryView {
            kind,
            can_send_again: false,
            sent_again: None,
        };
        assert_eq!(
            wire(&view),
            json!({"kind": wire_value, "canSendAgain": false})
        );
    }
    let copy = SendRecoveryView {
        kind: SendRecoveryKind::UnconfirmedRemoved,
        can_send_again: false,
        sent_again: Some(SentAgainView {
            message_id: "copy-1".into(),
            conversation_id: None,
        }),
    };
    assert_eq!(
        wire(&copy),
        json!({
            "kind": "unconfirmed-removed",
            "canSendAgain": false,
            "sentAgain": {"messageId": "copy-1"}
        })
    );
    assert_eq!(
        wire(&SentAgainView {
            message_id: "copy-1".into(),
            conversation_id: None,
        }),
        json!({"messageId": "copy-1"})
    );
}

#[test]
fn reaction_json_is_unchanged() {
    assert_eq!(
        wire(&MessageReactionView {
            emoji: "👍".into(),
            actors: vec![
                ReactionActorView {
                    is_self: true,
                    address: None,
                },
                ReactionActorView {
                    is_self: false,
                    address: Some("+15555550101".into()),
                },
            ],
        }),
        json!({
            "emoji": "👍",
            "actors": [
                {"self": true},
                {"self": false, "address": "+15555550101"}
            ]
        })
    );
    assert_eq!(
        wire(&MessageReactionView {
            emoji: "❤️".into(),
            actors: vec![],
        }),
        json!({"emoji": "❤️", "actors": []})
    );
}

#[test]
fn own_reaction_request_json_is_unchanged() {
    assert_eq!(
        wire(&OwnReactionRequestView {
            request_id: "req-1".into(),
            emoji: Some("👍".into()),
            previous_emoji: None,
            state: OwnReactionRequestState::Sending,
            refusal: None,
        }),
        json!({"requestId": "req-1", "emoji": "👍", "state": "sending"})
    );
    assert_eq!(
        wire(&OwnReactionRequestView {
            request_id: "req-1".into(),
            emoji: None,
            previous_emoji: Some("❤️".into()),
            state: OwnReactionRequestState::NotSent,
            refusal: Some(OwnReactionRefusal::InvalidEmoji),
        }),
        json!({
            "requestId": "req-1",
            "emoji": null,
            "previousEmoji": "❤️",
            "state": "not_sent",
            "refusal": "invalid_emoji"
        })
    );
    for (state, wire_value) in [
        (OwnReactionRequestState::Sending, "sending"),
        (OwnReactionRequestState::NotSent, "not_sent"),
        (OwnReactionRequestState::Unknown, "unknown"),
    ] {
        let view = OwnReactionRequestView {
            request_id: "req-1".into(),
            emoji: Some("👍".into()),
            previous_emoji: None,
            state,
            refusal: None,
        };
        assert_eq!(
            wire(&view),
            json!({"requestId": "req-1", "emoji": "👍", "state": wire_value})
        );
    }
    for (refusal, wire_value) in [
        (OwnReactionRefusal::Expired, "expired"),
        (
            OwnReactionRefusal::MessageUnavailable,
            "message_unavailable",
        ),
        (OwnReactionRefusal::NotRcs, "not_rcs"),
        (OwnReactionRefusal::LinkUnavailable, "link_unavailable"),
        (OwnReactionRefusal::Rejected, "rejected"),
        (OwnReactionRefusal::Busy, "busy"),
        (OwnReactionRefusal::InvalidEmoji, "invalid_emoji"),
    ] {
        let view = OwnReactionRequestView {
            request_id: "req-1".into(),
            emoji: Some("👍".into()),
            previous_emoji: None,
            state: OwnReactionRequestState::Sending,
            refusal: Some(refusal),
        };
        assert_eq!(
            wire(&view),
            json!({"requestId": "req-1", "emoji": "👍", "state": "sending", "refusal": wire_value})
        );
    }
}

#[test]
fn message_json_is_unchanged() {
    assert_eq!(wire(&message(MessageSender::Other)), minimal_message_json());
    assert!(
        wire(&message(MessageSender::Other))
            .get("rcsReported")
            .is_none()
    );
    assert_eq!(
        wire(&message(MessageSender::SelfSent)),
        with_field(minimal_message_json(), "sender", json!("self"))
    );

    let full = MessageView {
        network: None,
        network_placeholder: None,
        sender_address: Some("+15555550100".into()),
        one_time_code: Some("123456".into()),
        status: Some(MessageStatus::Read),
        status_at: Some("1700000000001".into()),
        group_hint: Some(GroupHint::MembersChanged),
        attachments: vec![attachment(AttachmentStateDto::Ready)],
        transport: Some(MessageTransport::Rcs),
        subject: Some("Subject".into()),
        participants: Some(vec!["+15555550100".into()]),
        rcs_reported: true,
        send_cancellation: Some(SendCancellationView {
            state: SendCancellationStateDto::TooLate,
            can_cancel: false,
            requires_gateway_update: true,
        }),
        send_recovery: Some(SendRecoveryView {
            kind: SendRecoveryKind::UnconfirmedRemovedCancel,
            can_send_again: false,
            sent_again: Some(SentAgainView {
                message_id: "copy-1".into(),
                conversation_id: None,
            }),
        }),
        sent_again: Some(SentAgainView {
            message_id: "copy-2".into(),
            conversation_id: None,
        }),
        reactions: Some(vec![MessageReactionView {
            emoji: "👍".into(),
            actors: vec![
                ReactionActorView {
                    is_self: true,
                    address: None,
                },
                ReactionActorView {
                    is_self: false,
                    address: Some("+15555550101".into()),
                },
            ],
        }]),
        own_reaction_request: Some(OwnReactionRequestView {
            request_id: "req-1".into(),
            emoji: None,
            previous_emoji: Some("❤️".into()),
            state: OwnReactionRequestState::NotSent,
            refusal: Some(OwnReactionRefusal::InvalidEmoji),
        }),
        reactable: Some(ReactionRouteDto::Native),
        ..message(MessageSender::Other)
    };
    assert_eq!(
        wire(&full),
        json!({
            "id": "message-1",
            "revision": "7",
            "sender": "other",
            "senderAddress": "+15555550100",
            "body": "",
            "oneTimeCode": "123456",
            "timestamp": "",
            "status": "read",
            "statusAt": "1700000000001",
            "groupHint": "members_changed",
            "attachments": [{
                "id": "attachment-1",
                "name": "photo.jpg",
                "mediaType": "image/jpeg",
                "byteSize": 42,
                "state": "ready"
            }],
            "transport": "rcs",
            "subject": "Subject",
            "participants": ["+15555550100"],
            "rcsReported": true,
            "sendCancellation": {"state": "too-late", "canCancel": false, "requiresGatewayUpdate": true},
            "sendRecovery": {
                "kind": "unconfirmed-removed-cancel",
                "canSendAgain": false,
                "sentAgain": {"messageId": "copy-1"}
            },
            "sentAgain": {"messageId": "copy-2"},
            "reactions": [{
                "emoji": "👍",
                "actors": [{"self": true}, {"self": false, "address": "+15555550101"}]
            }],
            "ownReactionRequest": {
                "requestId": "req-1",
                "emoji": null,
                "previousEmoji": "❤️",
                "state": "not_sent",
                "refusal": "invalid_emoji"
            },
            "reactable": "native"
        })
    );
}

#[test]
fn ordered_at_json_adds_only_ordered_at() {
    let view = MessageView {
        network: None,
        network_placeholder: None,
        ordered_at: Some("1700000000000".into()),
        ..message(MessageSender::Other)
    };
    assert_eq!(
        wire(&view),
        with_field(minimal_message_json(), "orderedAt", json!("1700000000000"))
    );
}

#[test]
fn reply_json_adds_only_reply_to() {
    let available = MessageView {
        network: None,
        network_placeholder: None,
        reply_to: Some(MessageReplyView {
            message_id: "target-1".into(),
            sender: MessageSender::SelfSent,
            sender_address: None,
            sender_name: None,
            excerpt: Some("Original text".into()),
            available: true,
        }),
        ..message(MessageSender::Other)
    };
    assert_eq!(
        wire(&available),
        with_field(
            minimal_message_json(),
            "replyTo",
            json!({"messageId": "target-1", "sender": "self", "excerpt": "Original text", "available": true}),
        )
    );

    let unavailable = MessageView {
        network: None,
        network_placeholder: None,
        reply_to: Some(MessageReplyView {
            message_id: "missing-1".into(),
            sender: MessageSender::Other,
            sender_address: Some("+15555550100".into()),
            sender_name: None,
            excerpt: None,
            available: false,
        }),
        ..message(MessageSender::Other)
    };
    assert_eq!(
        wire(&unavailable),
        with_field(
            minimal_message_json(),
            "replyTo",
            json!({"messageId": "missing-1", "sender": "other", "senderAddress": "+15555550100", "available": false}),
        )
    );
}

#[test]
fn message_union_values_are_unchanged() {
    for (sender, wire_value) in [
        (MessageSender::SelfSent, "self"),
        (MessageSender::Other, "other"),
    ] {
        assert_eq!(
            wire(&message(sender)),
            with_field(minimal_message_json(), "sender", json!(wire_value))
        );
    }
    for (status, wire_value) in [
        (MessageStatus::QueuedLocal, "queued-local"),
        (MessageStatus::ServerAccepted, "server-accepted"),
        (MessageStatus::GatewayPersisted, "gateway-persisted"),
        (MessageStatus::Preparing, "preparing"),
        (MessageStatus::Submitted, "submitted"),
        (MessageStatus::Sent, "sent"),
        (MessageStatus::DeliveryConfirmed, "delivery-confirmed"),
        (MessageStatus::FailedBeforeSubmit, "failed-before-submit"),
        (MessageStatus::FailedConfirmed, "failed-confirmed"),
        (MessageStatus::Unknown, "unknown"),
        (MessageStatus::Read, "read"),
    ] {
        let view = MessageView {
            network: None,
            network_placeholder: None,
            status: Some(status),
            ..message(MessageSender::Other)
        };
        assert_eq!(
            wire(&view),
            with_field(minimal_message_json(), "status", json!(wire_value))
        );
    }
    for (group_hint, wire_value) in [
        (GroupHint::MembersChanged, "members_changed"),
        (GroupHint::UpdateRequired, "update_required"),
        (GroupHint::Withdrawn, "withdrawn"),
        (GroupHint::CreateUnknown, "create_unknown"),
        (GroupHint::CreateNotRcs, "create_not_rcs"),
    ] {
        let view = MessageView {
            network: None,
            network_placeholder: None,
            group_hint: Some(group_hint),
            ..message(MessageSender::Other)
        };
        assert_eq!(
            wire(&view),
            with_field(minimal_message_json(), "groupHint", json!(wire_value))
        );
    }
    for (transport, wire_value) in [
        (MessageTransport::Sms, "sms"),
        (MessageTransport::Mms, "mms"),
        (MessageTransport::Rcs, "rcs"),
    ] {
        let view = MessageView {
            network: None,
            network_placeholder: None,
            transport: Some(transport),
            ..message(MessageSender::Other)
        };
        assert_eq!(
            wire(&view),
            with_field(minimal_message_json(), "transport", json!(wire_value))
        );
    }
    for (reactable, wire_value) in [
        (ReactionRouteDto::Native, "native"),
        (ReactionRouteDto::Text, "text"),
    ] {
        let view = MessageView {
            network: None,
            network_placeholder: None,
            reactable: Some(reactable),
            ..message(MessageSender::Other)
        };
        assert_eq!(
            wire(&view),
            with_field(minimal_message_json(), "reactable", json!(wire_value))
        );
    }
}

#[test]
fn media_metadata_preview_is_nested_in_attachment_json() {
    let meta = MediaMetadataView {
        width: None,
        height: None,
        duration_ms: None,
        thumbnail: None,
        preview_unavailable: Some(MediaPreviewUnavailable::ThumbnailUnavailable),
    };
    let view = AttachmentView {
        media_meta: Some(Box::new(meta)),
        ..attachment(AttachmentStateDto::Ready)
    };
    assert_eq!(
        wire(&view),
        json!({
            "id": "attachment-1",
            "name": "photo.jpg",
            "mediaType": "image/jpeg",
            "byteSize": 42,
            "state": "ready",
            "mediaMeta": {"previewUnavailable": "thumbnail_unavailable"}
        })
    );
}
