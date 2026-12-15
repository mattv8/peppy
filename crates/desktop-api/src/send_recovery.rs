//! Recovery state of a carrier SMS or MMS whose send may not have reached the carrier. Native and
//! browser hosts project it with the same function, from the message and the host's verified
//! revoked-device set. Only display facts are returned; the core decides what a copy may do.
use peppy_client_core::{Client, Direction, Error, Message, SendRouteKind, SendState, Transport};
use serde::Serialize;
use std::collections::HashSet;

/// Kind of a recovery state the UI reads as `SendRecoveryView.kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "kebab-case")]
pub enum SendRecoveryKind {
    NotSent,
    UnconfirmedRemoved,
    UnconfirmedRemovedCancel,
}

/// The message-level recovery state the UI reads as `MessageView.sendRecovery`.
#[derive(Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct SendRecoveryView {
    pub kind: SendRecoveryKind,
    pub can_send_again: bool,
    /// The "Send again" copy of this message, when this device holds it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sent_again: Option<SentAgainView>,
}

#[derive(Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct SentAgainView {
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub conversation_id: Option<String>,
}

pub(crate) fn sent_again_view(
    client: &Client,
    message: &Message,
) -> Result<Option<SentAgainView>, Error> {
    let Some(message_id) = message.sent_again_message_id else {
        return Ok(None);
    };
    let original = message.payload.record.conversation_id;
    let original_effective = client.conversation_redirect(original)?.unwrap_or(original);
    let conversation_id = if let Some(copy) = message.sent_again_conversation_id {
        let effective = client.conversation_redirect(copy)?.unwrap_or(copy);
        (effective != original_effective).then(|| effective.to_string())
    } else {
        None
    };
    Ok(Some(SentAgainView {
        message_id: message_id.to_string(),
        conversation_id,
    }))
}

/// Projects the recovery state of one message. `revoked_devices` is the host's verified roster
/// (an empty set until the roster has loaded). A device that is not in the set is not revoked.
pub fn send_recovery_view(
    client: &Client,
    message: &Message,
    revoked_devices: &HashSet<String>,
) -> Result<Option<SendRecoveryView>, Error> {
    if message.payload.direction != Direction::Outgoing
        || !matches!(message.payload.transport, Transport::Sms | Transport::Mms)
        || message.send_route == Some(SendRouteKind::Rcs)
    {
        return Ok(None);
    }
    let kind = match message.send_state {
        Some(SendState::FailedBeforeSubmission) if message.send_refusal.is_none() => {
            SendRecoveryKind::NotSent
        }
        Some(SendState::QueuedLocal | SendState::AcceptedServer | SendState::PersistedGateway)
            if target_revoked(message, revoked_devices) =>
        {
            if message.send_cancel_requested {
                SendRecoveryKind::UnconfirmedRemovedCancel
            } else {
                SendRecoveryKind::UnconfirmedRemoved
            }
        }
        _ => return Ok(None),
    };
    let sent_again = sent_again_view(client, message)?;
    // The core refuses a copy for any group conversation; `group_view` is the closest public fact.
    // It also reports a one-member roster as a group, which only hides the button (never shows one
    // the core would refuse). A route the core cannot establish (`None`) is shown but not offered.
    let can_send_again = message.send_route == Some(SendRouteKind::Carrier)
        && kind != SendRecoveryKind::UnconfirmedRemovedCancel
        && sent_again.is_none()
        && client
            .group_view(
                client
                    .conversation_redirect(message.payload.record.conversation_id)?
                    .unwrap_or(message.payload.record.conversation_id),
            )?
            .is_none();
    Ok(Some(SendRecoveryView {
        kind,
        can_send_again,
        sent_again,
    }))
}

fn target_revoked(message: &Message, revoked_devices: &HashSet<String>) -> bool {
    message
        .target_gateway_id
        .is_some_and(|target| revoked_devices.contains(&target.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_client_core::{
        ClientConfig, ConversationId, DatabaseKey, DeviceId, MessageId, MessagePayload,
        MessageRecord, OutgoingSms, SourceSequence,
    };
    use std::str::FromStr;

    struct Fixture {
        _directory: tempfile::TempDir,
        path: std::path::PathBuf,
        client: Client,
    }

    fn fixture() -> Fixture {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("send-recovery.db");
        let client = Client::open(
            ClientConfig {
                database_path: path.clone(),
                vault_id: peppy_client_core::VaultId::new(),
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap();
        Fixture {
            _directory: directory,
            path,
            client,
        }
    }

    fn message(
        transport: Transport,
        direction: Direction,
        conversation: ConversationId,
    ) -> Message {
        Message {
            payload: MessagePayload {
                reply_to: None,
                record: MessageRecord {
                    message_id: MessageId::new(),
                    conversation_id: conversation,
                    source_sequence: SourceSequence(1),
                    attachments: vec![],
                },
                source_device_id: DeviceId::new(),
                provider_message_id: None,
                sender_address: None,
                recipients: vec!["+15555550123".into()],
                subject: None,
                body: "Hello".into(),
                transport,
                direction,
                rcs_capture: false,
                imported: false,
                sent_at_ms: Some(2),
                ordered_at_ms: None,
                mms_context: None,
            },
            seen: true,
            send_state: Some(SendState::QueuedLocal),
            status_at_ms: None,
            send_refusal: None,
            target_gateway_id: Some(DeviceId::new()),
            send_cancel_requested: false,
            sent_again_message_id: None,
            sent_again_conversation_id: None,
            send_route: Some(SendRouteKind::Carrier),
            reactions: Vec::new(),
            own_reaction_request: None,
            reactable: None,
        }
    }

    fn revoked(message: &Message) -> HashSet<String> {
        HashSet::from([message.target_gateway_id.unwrap().to_string()])
    }

    fn project(
        client: &Client,
        message: &Message,
        revoked: &HashSet<String>,
    ) -> Option<SendRecoveryView> {
        send_recovery_view(client, message, revoked).unwrap()
    }

    #[test]
    fn a_failed_before_submission_send_is_not_sent_and_can_be_sent_again() {
        let fixture = fixture();
        let mut outgoing = message(Transport::Sms, Direction::Outgoing, ConversationId::new());
        outgoing.send_state = Some(SendState::FailedBeforeSubmission);

        let view = project(&fixture.client, &outgoing, &HashSet::new()).unwrap();

        assert_eq!(view.kind, SendRecoveryKind::NotSent);
        assert!(view.can_send_again);
        assert!(view.sent_again.is_none());
    }

    #[test]
    fn a_send_routed_over_rcs_has_no_recovery_state_even_when_stored_as_sms() {
        let fixture = fixture();
        let mut outgoing = message(Transport::Sms, Direction::Outgoing, ConversationId::new());
        outgoing.send_state = Some(SendState::FailedBeforeSubmission);
        outgoing.send_route = Some(SendRouteKind::Rcs);

        assert!(project(&fixture.client, &outgoing, &HashSet::new()).is_none());
    }

    #[test]
    fn a_send_whose_route_is_unknown_shows_the_kind_but_no_button() {
        let fixture = fixture();
        let mut outgoing = message(Transport::Sms, Direction::Outgoing, ConversationId::new());
        outgoing.send_state = Some(SendState::FailedBeforeSubmission);
        outgoing.send_route = None;

        let view = project(&fixture.client, &outgoing, &HashSet::new()).unwrap();

        assert_eq!(view.kind, SendRecoveryKind::NotSent);
        assert!(!view.can_send_again);
        let mut removed = message(Transport::Sms, Direction::Outgoing, ConversationId::new());
        removed.send_route = None;
        let roster = revoked(&removed);
        let view = project(&fixture.client, &removed, &roster).unwrap();
        assert_eq!(view.kind, SendRecoveryKind::UnconfirmedRemoved);
        assert!(!view.can_send_again);
    }

    #[test]
    fn a_failed_send_with_a_refusal_reason_has_no_recovery_state() {
        let fixture = fixture();
        let mut outgoing = message(Transport::Sms, Direction::Outgoing, ConversationId::new());
        outgoing.send_state = Some(SendState::FailedBeforeSubmission);
        outgoing.send_refusal = Some(peppy_client_core::SendRefusalReason::CreateNotRcs);

        assert!(project(&fixture.client, &outgoing, &HashSet::new()).is_none());
    }

    #[test]
    fn a_waiting_send_to_a_revoked_phone_is_unconfirmed_removed() {
        let fixture = fixture();
        for state in [
            SendState::QueuedLocal,
            SendState::AcceptedServer,
            SendState::PersistedGateway,
        ] {
            let mut outgoing = message(Transport::Mms, Direction::Outgoing, ConversationId::new());
            outgoing.send_state = Some(state);
            let view = project(&fixture.client, &outgoing, &revoked(&outgoing)).unwrap();

            assert_eq!(view.kind, SendRecoveryKind::UnconfirmedRemoved, "{state:?}");
            assert!(view.can_send_again);
        }
    }

    #[test]
    fn a_target_that_is_not_revoked_has_no_recovery_state() {
        let fixture = fixture();
        let outgoing = message(Transport::Sms, Direction::Outgoing, ConversationId::new());
        let other = HashSet::from([DeviceId::new().to_string()]);

        assert!(project(&fixture.client, &outgoing, &other).is_none());
        assert!(project(&fixture.client, &outgoing, &HashSet::new()).is_none());
    }

    #[test]
    fn a_message_without_a_target_has_no_recovery_state_even_when_roster_is_known() {
        let fixture = fixture();
        let mut outgoing = message(Transport::Sms, Direction::Outgoing, ConversationId::new());
        outgoing.target_gateway_id = None;
        let all = HashSet::from([DeviceId::new().to_string()]);

        assert!(project(&fixture.client, &outgoing, &all).is_none());
    }

    #[test]
    fn a_revoked_phone_with_a_confirmed_or_unknown_outcome_has_no_recovery_state() {
        let fixture = fixture();
        for state in [
            SendState::SubmittedToOs,
            SendState::Sent,
            SendState::Delivered,
            SendState::OutcomeUnknown,
            SendState::FailedConfirmed,
        ] {
            let mut outgoing = message(Transport::Sms, Direction::Outgoing, ConversationId::new());
            outgoing.send_state = Some(state);
            assert!(
                project(&fixture.client, &outgoing, &revoked(&outgoing)).is_none(),
                "{state:?} must never offer a copy"
            );
        }
    }

    #[test]
    fn a_cancellation_request_shows_the_cancel_kind_without_a_button() {
        let fixture = fixture();
        let mut outgoing = message(Transport::Sms, Direction::Outgoing, ConversationId::new());
        outgoing.send_cancel_requested = true;

        let view = project(&fixture.client, &outgoing, &revoked(&outgoing)).unwrap();

        assert_eq!(view.kind, SendRecoveryKind::UnconfirmedRemovedCancel);
        assert!(!view.can_send_again);
    }

    #[test]
    fn a_sent_again_copy_is_reported_and_closes_the_button() {
        let fixture = fixture();
        let copy = MessageId::new();
        let mut outgoing = message(Transport::Sms, Direction::Outgoing, ConversationId::new());
        outgoing.send_state = Some(SendState::FailedBeforeSubmission);
        outgoing.sent_again_message_id = Some(copy);

        let view = project(&fixture.client, &outgoing, &HashSet::new()).unwrap();

        assert_eq!(view.kind, SendRecoveryKind::NotSent);
        assert!(!view.can_send_again);
        assert_eq!(
            view.sent_again,
            Some(SentAgainView {
                message_id: copy.to_string(),
                conversation_id: None,
            })
        );
    }

    #[test]
    fn copy_conversation_is_only_serialized_when_different_in_both_projections() {
        let fixture = fixture();
        let original = ConversationId::new();
        let other = ConversationId::new();
        let mut outgoing = message(Transport::Sms, Direction::Outgoing, original);
        outgoing.send_state = Some(SendState::FailedBeforeSubmission);
        let copy = MessageId::new();
        outgoing.sent_again_message_id = Some(copy);
        for (conversation, expected) in [
            (original, serde_json::json!({"messageId": copy.to_string()})),
            (
                other,
                serde_json::json!({"messageId": copy.to_string(), "conversationId": other.to_string()}),
            ),
        ] {
            outgoing.sent_again_conversation_id = Some(conversation);
            let recovery = send_recovery_view(&fixture.client, &outgoing, &HashSet::new())
                .unwrap()
                .unwrap();
            assert_eq!(serde_json::to_value(recovery.sent_again).unwrap(), expected);
            let replies =
                crate::rcs_receive::page_reply_summaries(&fixture.client, &[&outgoing]).unwrap();
            let view = crate::rcs_receive::message_view_in_page(
                &fixture.client,
                &outgoing,
                vec![],
                &HashSet::new(),
                &replies,
            )
            .unwrap();
            assert_eq!(serde_json::to_value(view.sent_again).unwrap(), expected);
        }
    }

    #[test]
    fn rcs_and_incoming_messages_never_get_a_recovery_state() {
        let fixture = fixture();
        let mut rcs = message(Transport::Rcs, Direction::Outgoing, ConversationId::new());
        rcs.send_state = Some(SendState::FailedBeforeSubmission);
        let mut incoming = message(Transport::Sms, Direction::Incoming, ConversationId::new());
        incoming.send_state = None;

        assert!(project(&fixture.client, &rcs, &HashSet::new()).is_none());
        assert!(project(&fixture.client, &incoming, &HashSet::new()).is_none());
    }

    #[test]
    fn a_group_conversation_shows_the_kind_but_no_button() {
        let fixture = fixture();
        let conversation = ConversationId::new();
        {
            let db = rusqlite::Connection::open(&fixture.path).unwrap();
            db.execute_batch(
                "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
            )
            .unwrap();
            db.execute(
                "INSERT INTO conversation_group_members(conversation_id, canonical_address) VALUES(?,?),(?,?)",
                rusqlite::params![
                    conversation.to_string(),
                    "+15551230001",
                    conversation.to_string(),
                    "+15551230002"
                ],
            )
            .unwrap();
        }
        let mut outgoing = message(Transport::Mms, Direction::Outgoing, conversation);
        outgoing.send_state = Some(SendState::FailedBeforeSubmission);

        let view = project(&fixture.client, &outgoing, &HashSet::new()).unwrap();

        assert_eq!(view.kind, SendRecoveryKind::NotSent);
        assert!(!view.can_send_again);
    }

    #[test]
    fn the_projection_serializes_camel_case_and_omits_an_absent_copy() {
        let view = SendRecoveryView {
            kind: SendRecoveryKind::NotSent,
            can_send_again: true,
            sent_again: None,
        };
        let value = serde_json::to_value(&view).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"kind": "not-sent", "canSendAgain": true})
        );

        let copy = SendRecoveryView {
            kind: SendRecoveryKind::UnconfirmedRemoved,
            can_send_again: false,
            sent_again: Some(SentAgainView {
                message_id: "message-copy".into(),
                conversation_id: None,
            }),
        };
        assert_eq!(
            serde_json::to_value(&copy).unwrap(),
            serde_json::json!({
                "kind": "unconfirmed-removed",
                "canSendAgain": false,
                "sentAgain": {"messageId": "message-copy"}
            })
        );
    }

    #[test]
    fn a_queued_sms_to_a_phone_that_is_later_revoked_is_offered_a_copy() {
        let fixture = fixture();
        let gateway = DeviceId::new();
        let conversation = ConversationId::new();
        fixture
            .client
            .queue_send(
                OutgoingSms {
                    conversation_id: conversation,
                    recipients: vec!["+15555550123".into()],
                    body: "stranded".into(),
                },
                peppy_client_core::GatewayRoute::Carrier {
                    gateway_device_id: gateway,
                    subscription_id: "sim-1".into(),
                },
            )
            .unwrap();
        let stored = fixture
            .client
            .messages(conversation)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        let roster = HashSet::from([gateway.to_string()]);

        let view = project(&fixture.client, &stored, &roster).unwrap();

        assert_eq!(view.kind, SendRecoveryKind::UnconfirmedRemoved);
        assert!(view.can_send_again);
        assert!(project(&fixture.client, &stored, &HashSet::new()).is_none());
        assert_eq!(
            stored.target_gateway_id,
            Some(DeviceId::from_str(&gateway.to_string()).unwrap())
        );
    }

    /// Stores the redirect a converged merge leaves behind, the same row the core writes.
    fn seed_converged_merge(
        path: &std::path::Path,
        source: ConversationId,
        target: ConversationId,
    ) {
        let db = rusqlite::Connection::open(path).unwrap();
        db.execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
        db.execute(
            "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
            rusqlite::params![source.to_string(), target.to_string()],
        )
        .unwrap();
    }

    /// The copy as both projections serialize it: (recovery view, message view).
    fn sent_again_json(
        fixture: &Fixture,
        outgoing: &Message,
    ) -> (serde_json::Value, serde_json::Value) {
        let recovery = project(&fixture.client, outgoing, &HashSet::new()).unwrap();
        let replies =
            crate::rcs_receive::page_reply_summaries(&fixture.client, &[outgoing]).unwrap();
        let view = crate::rcs_receive::message_view_in_page(
            &fixture.client,
            outgoing,
            vec![],
            &HashSet::new(),
            &replies,
        )
        .unwrap();
        (
            serde_json::to_value(recovery.sent_again).unwrap(),
            serde_json::to_value(view.sent_again).unwrap(),
        )
    }

    #[test]
    fn merged_carrier_source_into_rcs_target_omits_copy_conversation_id() {
        for carrier_is_lower in [true, false] {
            let fixture = fixture();
            let (first, second) = (ConversationId::new(), ConversationId::new());
            let (low, high) = if first.to_string() < second.to_string() {
                (first, second)
            } else {
                (second, first)
            };
            let (carrier, rcs) = if carrier_is_lower {
                (low, high)
            } else {
                (high, low)
            };
            let copy = MessageId::new();
            let mut outgoing = message(Transport::Sms, Direction::Outgoing, carrier);
            outgoing.send_state = Some(SendState::FailedBeforeSubmission);
            outgoing.sent_again_message_id = Some(copy);
            outgoing.sent_again_conversation_id = Some(rcs);

            assert_eq!(fixture.client.conversation_redirect(carrier).unwrap(), None);
            let before = serde_json::json!({
                "messageId": copy.to_string(),
                "conversationId": rcs.to_string()
            });
            assert_eq!(
                sent_again_json(&fixture, &outgoing),
                (before.clone(), before),
                "carrier {carrier} into rcs {rcs} before convergence"
            );

            seed_converged_merge(&fixture.path, carrier, rcs);
            assert_eq!(
                fixture.client.conversation_redirect(carrier).unwrap(),
                Some(rcs)
            );
            let recovery = project(&fixture.client, &outgoing, &HashSet::new()).unwrap();
            assert_eq!(
                recovery.sent_again,
                Some(SentAgainView {
                    message_id: copy.to_string(),
                    conversation_id: None,
                })
            );
            let after = serde_json::json!({"messageId": copy.to_string()});
            assert_eq!(
                sent_again_json(&fixture, &outgoing),
                (after.clone(), after),
                "carrier {carrier} into rcs {rcs} after convergence"
            );
        }
    }
}
