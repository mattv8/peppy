//! Bridge event payload decoding (decisions.md "Bridge event payloads v1"). Inline cases until the
//! shared fixture `packages/contracts/fixtures/connector-event-payloads.json` exists.

use peppy_client_core::networks::payload::{
    NetworkAttachmentState, NetworkDirection, NetworkPlaceholder, network_conversation_id,
    network_message_id,
};
use peppy_connector::{
    bridge_protocol::{Event, EventKind},
    inbound::{Decoded, InboundError, PendingMedia, decode_event},
};
use serde_json::{Value, json};
use uuid::Uuid;

const NETWORK: &str = "whatsapp";
const ACCOUNT: &str = "acct1";

fn event(kind: EventKind, payload: Value) -> Event {
    Event {
        seq: 1,
        network: NETWORK.into(),
        account_id: ACCOUNT.into(),
        kind,
        payload,
    }
}

fn message(extra: Value) -> Value {
    let mut base = json!({
        "messageRef": "m1",
        "conversationRef": "chat1",
        "direction": "incoming",
        "senderRef": "alice",
        "text": "hello",
        "sentAtMs": 1000,
        "attachments": [],
        "placeholder": "none",
        "imported": false
    });
    merge(&mut base, extra);
    base
}

fn merge(base: &mut Value, extra: Value) {
    if let (Some(base), Value::Object(extra)) = (base.as_object_mut(), extra) {
        for (key, value) in extra {
            if value.is_null() {
                base.remove(&key);
            } else {
                base.insert(key, value);
            }
        }
    }
}

fn refused(kind: EventKind, payload: Value) -> bool {
    matches!(
        decode_event(&event(kind, payload)),
        Err(InboundError::Rejected(_))
    )
}

// ---- valid cases ----

#[test]
fn conversation_decodes_with_its_derived_id() {
    let decoded = decode_event(&event(
        EventKind::Conversation,
        json!({
            "conversationRef": "chat1",
            "type": "group",
            "title": "Family",
            "participants": [{ "ref": "alice", "name": "Alice" }, { "ref": "bob" }],
            "ephemeralTimerS": 86400,
            "updatedAtMs": 1000
        }),
    ))
    .unwrap();

    let Decoded::Conversation(conversation) = decoded else {
        panic!("not a conversation");
    };
    assert_eq!(
        conversation.conversation_id,
        network_conversation_id(NETWORK, ACCOUNT, "chat1")
    );
    assert_eq!(conversation.participants.len(), 2);
    assert_eq!(conversation.ephemeral_timer_s, Some(86400));
}

#[test]
fn incoming_message_decodes_with_derived_ids() {
    let decoded = decode_event(&event(EventKind::Message, message(json!({})))).unwrap();

    let Decoded::Message { message, .. } = decoded else {
        panic!("not a message");
    };
    assert_eq!(
        message.message_id,
        network_message_id(NETWORK, ACCOUNT, "chat1", "m1")
    );
    assert_eq!(message.direction, NetworkDirection::Incoming);
    assert_eq!(message.request_id, None);
}

#[test]
fn outgoing_echo_keeps_its_request_id() {
    let request = Uuid::new_v4();
    let decoded = decode_event(&event(
        EventKind::Message,
        message(json!({
            "direction": "outgoing",
            "requestId": request.hyphenated().to_string(),
            "senderRef": "me"
        })),
    ))
    .unwrap();

    let Decoded::Message { message, .. } = decoded else {
        panic!("not a message");
    };
    assert_eq!(message.direction, NetworkDirection::Outgoing);
    assert_eq!(message.request_id, Some(request));
}

#[test]
fn attachment_message_with_empty_text_is_valid() {
    let decoded = decode_event(&event(
        EventKind::Message,
        message(json!({
            "text": "",
            "attachments": [{
                "slot": 0,
                "mediaRef": "r1",
                "mediaType": "image/png",
                "name": "photo.png",
                "byteSize": 10
            }]
        })),
    ))
    .unwrap();

    let Decoded::Message { message, .. } = decoded else {
        panic!("not a message");
    };
    assert_eq!(message.attachments.len(), 1);
    assert_eq!(message.attachments[0].name, "photo.png");
}

#[test]
fn view_once_placeholder_with_no_text_is_valid() {
    let decoded = decode_event(&event(
        EventKind::Message,
        message(json!({ "text": "", "placeholder": "view_once" })),
    ))
    .unwrap();

    let Decoded::Message { message, .. } = decoded else {
        panic!("not a message");
    };
    assert_eq!(message.placeholder, NetworkPlaceholder::ViewOnce);
}

#[test]
fn message_update_text_and_deletion_decode() {
    let edit = decode_event(&event(
        EventKind::MessageUpdate,
        json!({
            "messageRef": "m1",
            "conversationRef": "chat1",
            "text": "edited",
            "deleted": false,
            "updatedAtMs": 2000
        }),
    ))
    .unwrap();
    let Decoded::MessageUpdate(update) = edit else {
        panic!("not an update");
    };
    assert_eq!(update.body.as_deref(), Some("edited"));
    assert!(!update.deleted);

    let deletion = decode_event(&event(
        EventKind::MessageUpdate,
        json!({
            "messageRef": "m1",
            "conversationRef": "chat1",
            "deleted": true,
            "updatedAtMs": 2000
        }),
    ))
    .unwrap();
    let Decoded::MessageUpdate(update) = deletion else {
        panic!("not an update");
    };
    assert_eq!(update.body, None);
    assert!(update.deleted);
}

#[test]
fn reactions_decode_as_the_full_set() {
    let decoded = decode_event(&event(
        EventKind::Reactions,
        json!({
            "messageRef": "m1",
            "conversationRef": "chat1",
            "reactions": [{ "senderRef": "alice", "senderName": "Alice", "emoji": "👍" }],
            "observedAtMs": 3000
        }),
    ))
    .unwrap();

    let Decoded::Reactions(set) = decoded else {
        panic!("not reactions");
    };
    assert_eq!(set.reactions.len(), 1);
    assert_eq!(
        set.message_id,
        network_message_id(NETWORK, ACCOUNT, "chat1", "m1")
    );
}

/// Every valid case of the shared fixture decodes; every invalid case is refused as a rejection.
/// Apply-level coverage belongs to the runtime tests, which hold a registered connector.
#[test]
fn shared_fixture_valid_cases_decode_and_invalid_cases_are_refused() {
    const FIXTURE: &str =
        include_str!("../../../packages/contracts/fixtures/connector-event-payloads.json");
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();

    let valid = fixture["valid"].as_array().unwrap();
    let invalid = fixture["invalid"].as_array().unwrap();
    assert!(!valid.is_empty() && !invalid.is_empty());
    for case in valid {
        let name = case["name"].as_str().unwrap();
        let kind: EventKind = serde_json::from_value(case["kind"].clone()).unwrap();
        let result = decode_event(&event(kind, case["payload"].clone()));
        assert!(result.is_ok(), "valid case {name} refused: {result:?}");
    }
    for case in invalid {
        let name = case["name"].as_str().unwrap();
        let kind: EventKind = serde_json::from_value(case["kind"].clone()).unwrap();
        let result = decode_event(&event(kind, case["payload"].clone()));
        assert!(
            matches!(result, Err(InboundError::Rejected(_))),
            "invalid case {name} was not refused: {result:?}"
        );
    }
}

#[test]
fn attachments_return_their_media_refs_with_the_message_and_slot() {
    let decoded = decode_event(&event(
        EventKind::Message,
        message(json!({
            "text": "",
            "attachments": [
                { "slot": 0, "mediaRef": "r-a", "mediaType": "image/png", "name": "a.png", "byteSize": 10 },
                { "slot": 3, "mediaRef": "r-b", "mediaType": "image/png", "name": "b.png", "byteSize": 20 }
            ]
        })),
    ))
    .unwrap();

    let Decoded::Message { message, media } = decoded else {
        panic!("not a message");
    };
    let expected = vec![
        PendingMedia {
            message_id: message.message_id,
            network: NETWORK.into(),
            account_id: ACCOUNT.into(),
            slot: 0,
            media_ref: "r-a".into(),
            media_type: "image/png".into(),
            name: "a.png".into(),
            byte_size: 10,
            sent_at_ms: 1000,
            imported: false,
        },
        PendingMedia {
            message_id: message.message_id,
            network: NETWORK.into(),
            account_id: ACCOUNT.into(),
            slot: 3,
            media_ref: "r-b".into(),
            media_type: "image/png".into(),
            name: "b.png".into(),
            byte_size: 20,
            sent_at_ms: 1000,
            imported: false,
        },
    ];
    assert_eq!(media, expected);
}

#[test]
fn attachment_sizes_map_to_too_large_with_their_real_size_up_to_four_gib() {
    let attachment = |size: u64| {
        message(json!({
            "text": "",
            "attachments": [{ "slot": 0, "mediaRef": "r", "mediaType": "video/mp4",
                               "name": "v.mp4", "byteSize": size }]
        }))
    };
    let four_gib: u64 = 4 * 1024 * 1024 * 1024;

    let Decoded::Message { message, .. } =
        decode_event(&event(EventKind::Message, attachment(40 * 1024 * 1024))).unwrap()
    else {
        panic!("not a message");
    };
    assert_eq!(
        message.attachments[0].state,
        NetworkAttachmentState::TooLarge
    );
    assert_eq!(message.attachments[0].byte_size, 40 * 1024 * 1024);

    let Decoded::Message { message, .. } =
        decode_event(&event(EventKind::Message, attachment(four_gib))).unwrap()
    else {
        panic!("not a message");
    };
    assert_eq!(message.attachments[0].byte_size, four_gib);

    match decode_event(&event(EventKind::Message, attachment(four_gib + 1))) {
        Err(InboundError::Rejected(reason)) => assert_eq!(reason, "attachment size"),
        other => panic!("above four GiB must be refused with its own reason, got {other:?}"),
    }
}

#[test]
fn read_resolves_both_ids_and_no_peppy_id_is_read_from_the_payload() {
    let decoded = decode_event(&event(
        EventKind::Read,
        json!({
            "conversationRef": "chat1",
            "readThroughRef": "m1",
            "readAtMs": 4000
        }),
    ))
    .unwrap();

    assert_eq!(
        decoded,
        Decoded::Read {
            conversation_id: network_conversation_id(NETWORK, ACCOUNT, "chat1"),
            read_through_message_id: network_message_id(NETWORK, ACCOUNT, "chat1", "m1"),
        }
    );
}

// ---- invalid cases: each one is refused ----

#[test]
fn unknown_fields_are_refused_for_every_kind() {
    assert!(refused(
        EventKind::Message,
        message(json!({ "conversationId": "spoofed" }))
    ));
    assert!(refused(
        EventKind::Conversation,
        json!({ "conversationRef": "c", "type": "direct", "title": "t",
                "participants": [], "updatedAtMs": 1, "extra": true })
    ));
    assert!(refused(
        EventKind::Read,
        json!({ "conversationRef": "c", "readThroughRef": "m", "readAtMs": 1, "extra": 1 })
    ));
}

#[test]
fn wrong_types_and_old_wording_are_refused() {
    assert!(refused(
        EventKind::Message,
        message(json!({ "sentAtMs": "1000" }))
    ));
    assert!(refused(
        EventKind::Message,
        message(json!({ "direction": "in" }))
    ));
    assert!(refused(
        EventKind::Conversation,
        json!({ "conversationRef": "c", "type": "channel", "title": "t",
                "participants": [], "updatedAtMs": 1 })
    ));
}

#[test]
fn request_id_is_refused_on_incoming_and_must_be_canonical() {
    let request = Uuid::new_v4();
    assert!(refused(
        EventKind::Message,
        message(json!({ "requestId": request.hyphenated().to_string() }))
    ));
    assert!(refused(
        EventKind::Message,
        message(json!({
            "direction": "outgoing",
            "requestId": request.hyphenated().to_string().to_uppercase()
        }))
    ));
}

#[test]
fn empty_text_needs_a_placeholder_or_an_attachment() {
    assert!(refused(EventKind::Message, message(json!({ "text": "" }))));
}

#[test]
fn nul_and_oversized_text_are_refused() {
    assert!(refused(
        EventKind::Message,
        message(json!({ "text": "a\u{0}b" }))
    ));
    let too_long = "x".repeat(65_537);
    assert!(refused(
        EventKind::Message,
        message(json!({ "text": too_long }))
    ));
    assert!(refused(
        EventKind::MessageUpdate,
        json!({ "messageRef": "m", "conversationRef": "c",
                "text": "x".repeat(65_537), "deleted": false, "updatedAtMs": 1 })
    ));
}

#[test]
fn attachment_bounds_are_enforced() {
    let attachment = |overrides: Value| {
        let mut base = json!({
            "slot": 0, "mediaRef": "r", "mediaType": "image/png",
            "name": "a.png", "byteSize": 10
        });
        merge(&mut base, overrides);
        base
    };
    let with = |items: Vec<Value>| message(json!({ "text": "", "attachments": items }));

    assert!(refused(
        EventKind::Message,
        with(vec![attachment(json!({ "slot": 16 }))])
    ));
    assert!(refused(
        EventKind::Message,
        with(vec![attachment(json!({ "name": "a/b.png" }))])
    ));
    assert!(refused(
        EventKind::Message,
        with(vec![attachment(json!({ "name": ".." }))])
    ));
    assert!(refused(
        EventKind::Message,
        with(vec![attachment(json!({ "mediaRef": "" }))])
    ));
    let seventeen: Vec<Value> = (0..17)
        .map(|slot| attachment(json!({ "slot": slot % 16 })))
        .collect();
    assert!(refused(EventKind::Message, with(seventeen)));
}

#[test]
fn update_must_be_exactly_one_of_text_or_deletion() {
    let both = json!({ "messageRef": "m", "conversationRef": "c", "text": "x",
                       "deleted": true, "updatedAtMs": 1 });
    let neither = json!({ "messageRef": "m", "conversationRef": "c",
                          "deleted": false, "updatedAtMs": 1 });
    assert!(refused(EventKind::MessageUpdate, both));
    assert!(refused(EventKind::MessageUpdate, neither));
}

#[test]
fn negative_message_and_read_times_are_refused() {
    assert!(refused(
        EventKind::Message,
        message(json!({ "sentAtMs": -1 }))
    ));
    // Fixture `read_at_negative`: the watermark time comes from the stored message, but a
    // negative `readAtMs` is still out of bounds.
    assert!(refused(
        EventKind::Read,
        json!({ "conversationRef": "c", "readThroughRef": "m", "readAtMs": -1 })
    ));
}

#[test]
fn reaction_bounds_are_enforced() {
    let reaction = json!({ "senderRef": "alice", "emoji": "" });
    assert!(refused(
        EventKind::Reactions,
        json!({ "messageRef": "m", "conversationRef": "c",
                "reactions": [reaction], "observedAtMs": 1 })
    ));
    let many: Vec<Value> = (0..65)
        .map(|_| json!({ "senderRef": "alice", "emoji": "👍" }))
        .collect();
    assert!(refused(
        EventKind::Reactions,
        json!({ "messageRef": "m", "conversationRef": "c",
                "reactions": many, "observedAtMs": 1 })
    ));
}

#[test]
fn read_without_its_target_is_refused() {
    assert!(refused(
        EventKind::Read,
        json!({ "conversationRef": "c", "readAtMs": 1 })
    ));
}

#[test]
fn a_placeholder_with_text_is_refused_by_the_core_rules() {
    assert!(refused(
        EventKind::Message,
        message(json!({ "text": "hidden", "placeholder": "view_once" }))
    ));
}
