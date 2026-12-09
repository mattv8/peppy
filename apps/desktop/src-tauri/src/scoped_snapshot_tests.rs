use crate::tests::{fixture_at, input, open, PHRASE};

#[test]
fn scoped_snapshot_group_member_changes_do_not_leak_other_group() {
    use peppy_desktop_api::compose::BeginComposeIntentInput;
    use peppy_desktop_api::group_member_change::GroupMemberChangeInput;
    use serde_json::json;

    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open(&fixture, &fixture.binding, &[]);
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let groups = [
        ["+14155552671", "+14155552672", "+14155552673"],
        ["+14155552781", "+14155552782", "+14155552783"],
    ];
    let conversations: Vec<_> = groups
        .iter()
        .map(|members| {
            let conversation = peppy_client_core::ConversationId::new();
            session
                .client
                .queue_mms(
                    peppy_client_core::OutgoingMms {
                        conversation_id: conversation,
                        recipients: members[..2].iter().map(|s| (*s).into()).collect(),
                        body: "history".into(),
                        attachment_ids: vec![],
                        subject: None,
                    },
                    peppy_protocol::GatewayRoute::Carrier {
                        gateway_device_id: fixture.binding.device_id.parse().unwrap(),
                        subscription_id: "sim".into(),
                    },
                )
                .unwrap();
            conversation
        })
        .collect();
    let records: Vec<_> = groups
        .iter()
        .enumerate()
        .map(|(index, members)| {
            let participants: Vec<_> = std::iter::once(("+14155550100", true))
            .chain(members[..2].iter().map(|member| (*member, false)))
            .map(|(number, own)| json!({
                "participant_id": format!("p-{number}"), "identifier_type": 1,
                "raw_number": number, "formatted_number": number, "participant_id_present": true,
                "number_present": true, "visible": true, "self": own, "canonical_address": number,
                "canonical_address_present": true, "display_name": ""
            })).collect();
            json!({"google_conversation_id": format!("group-{index}"), "conversation_type": 2,
            "conversation_status": 1, "classification": "eligible", "group": true,
            "visible_non_self_count": 2, "last_message_ms": 1000, "participants": participants,
            "name": format!("Group {index}"), "is_group_chat": true, "read_only": false,
            "invisible_participant_count": 0, "member_digest": format!("digest-{index}")})
        })
        .collect();
    let snapshot = json!({"code": "conversation_candidate_snapshot", "snapshot_token": "1:2:1",
        "generation": 1, "stream_epoch": 2, "revision": 1, "run_incarnation": "run",
        "pairing_evidence_id": "pairing", "complete": true, "conversations": records})
    .to_string();
    assert_eq!(
        session
            .client
            .ingest_group_candidates(&snapshot, 1000)
            .unwrap()
            .linked,
        2
    );
    session
        .client
        .publish_group_member_change_capability(true)
        .unwrap();
    session.set_status(|status| {
        status.gateways = vec![crate::tests::gateway(
            &fixture.binding.device_id,
            true,
            true,
        )]
    });
    let requests: Vec<_> = conversations
        .iter()
        .zip(groups.iter())
        .map(|(conversation, members)| {
            let result = session
                .request_group_member_change(&GroupMemberChangeInput {
                    conversation_id: conversation.to_string(),
                    action: "add".into(),
                    member: members[2].into(),
                })
                .unwrap();
            assert!(result.accepted);
            result.request_id.unwrap()
        })
        .collect();
    session
        .begin_compose_intent(&BeginComposeIntentInput {
            conversation_id: conversations[0].to_string(),
            recipient_ids: groups[0][..2].iter().map(|s| (*s).into()).collect(),
        })
        .unwrap();
    let (snapshot, _) = session
        .snapshot_scoped(
            &conversations[0].to_string(),
            None,
            crate::head(),
            None,
            Default::default(),
        )
        .unwrap();
    let value = serde_json::to_value(&snapshot).unwrap();
    let row = &value["conversations"][0];
    assert_eq!(row["composeIntent"], true);
    assert_eq!(row["group"]["memberChangeSettling"], true);
    assert_eq!(row["group"]["memberChanges"][0]["requestId"], requests[0]);
    assert_eq!(row["group"]["memberChanges"][0]["member"], groups[0][2]);
    let wire = serde_json::to_string(&snapshot).unwrap();
    for secret in std::iter::once(requests[1].as_str()).chain(groups[1]) {
        assert!(
            !wire.contains(secret),
            "foreign group value leaked: {secret}"
        );
    }
}
use peppy_client_core::IncomingSms;

#[test]
fn listed_conversation_with_new_draft_is_projected() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open(&fixture, &fixture.binding, &[]);
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let history = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+14155552671".into(),
            body: "history".into(),
            provider_message_id: Some(uuid::Uuid::new_v4().to_string()),
            imported: false,
        })
        .unwrap();
    let source = session.client.recipientless_compose_draft().unwrap();
    let moved = session
        .save_draft(&input(
            &source.draft_id.to_string(),
            &source.conversation_id.to_string(),
            "draft",
            &["+14155552671"],
            &source.revision.to_string(),
        ))
        .unwrap();
    assert_eq!(moved.conversation_id, history.conversation_id.to_string());
    let (snapshot, _) = session
        .snapshot_scoped(
            &moved.conversation_id,
            None,
            crate::head(),
            None,
            Default::default(),
        )
        .unwrap();
    assert_eq!(snapshot.conversations.len(), 1);
    assert!(snapshot.conversations[0].compose_intent);
    assert!(!snapshot.conversations[0].draft_only);
    assert_eq!(snapshot.draft.unwrap().text, "draft");
}

#[test]
fn scoped_projection_matches_active_and_excludes_other_rows() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open(&fixture, &fixture.binding, &[]);
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let mut ids = Vec::new();
    for (sender, body) in [
        ("+15555550100", "active message"),
        ("+15555550101", "distinctive other message"),
        ("+15555550102", "third message"),
    ] {
        ids.push(
            session
                .client
                .capture_incoming(IncomingSms {
                    conversation_id: None,
                    sender_address: sender.into(),
                    body: body.into(),
                    provider_message_id: Some(uuid::Uuid::new_v4().to_string()),
                    imported: false,
                })
                .unwrap()
                .conversation_id
                .to_string(),
        );
    }
    session
        .save_draft(&input("", &ids[0], "active draft", &[], "0"))
        .unwrap();
    let draft = session
        .save_draft(&input("", "", "other draft", &["+15555550999"], "0"))
        .unwrap();
    let (main, main_hydration) = session
        .snapshot(Some(&ids[0]), None, crate::head(), None, Default::default())
        .unwrap();
    let (scoped, scoped_hydration) = session
        .snapshot_scoped(&ids[0], None, crate::head(), None, Default::default())
        .unwrap();
    assert_eq!(main.conversations.len(), 4);
    assert!(main
        .conversations
        .iter()
        .any(|view| view.id == draft.conversation_id));
    assert_eq!(scoped.conversations.len(), 1);
    let main_view = main
        .conversations
        .iter()
        .find(|view| view.id == ids[0])
        .unwrap();
    assert_eq!(
        serde_json::to_value(main_view).unwrap(),
        serde_json::to_value(&scoped.conversations[0]).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&main.draft).unwrap(),
        serde_json::to_value(&scoped.draft).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&main.rcs_status).unwrap(),
        serde_json::to_value(&scoped.rcs_status).unwrap()
    );
    assert_eq!(main.active_conversation_id, scoped.active_conversation_id);
    assert_eq!(main_hydration, scoped_hydration);
    let wire = serde_json::to_string(&scoped).unwrap();
    for secret in [
        &ids[1],
        &draft.conversation_id,
        "+15555550101",
        "+15555550999",
        "distinctive other message",
    ] {
        assert!(!wire.contains(secret), "unexpected {secret}");
    }
    let (metadata, _) = session
        .snapshot_scoped_metadata_only(&ids[0], crate::head(), None, Default::default())
        .unwrap();
    assert_eq!(metadata.conversations.len(), 1);
    assert!(metadata.conversations[0].messages.is_empty());
    let (draft_snapshot, _) = session
        .snapshot_scoped(
            &draft.conversation_id,
            None,
            crate::head(),
            None,
            Default::default(),
        )
        .unwrap();
    assert_eq!(draft_snapshot.conversations.len(), 1);
    assert!(draft_snapshot.conversations[0].draft_only);
    assert!(draft_snapshot.conversations[0].compose_intent);
    let unknown = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        session
            .snapshot_scoped(&unknown, None, crate::head(), None, Default::default())
            .err()
            .unwrap()
            .code,
        "not-found"
    );

    let anchor = &main_view.messages[0].id;
    let (main_history, _) = session
        .snapshot(
            Some(&ids[0]),
            Some(anchor),
            crate::head(),
            None,
            Default::default(),
        )
        .unwrap();
    let (scoped_history, _) = session
        .snapshot_scoped(
            &ids[0],
            Some(anchor),
            crate::head(),
            None,
            Default::default(),
        )
        .unwrap();
    let main_history_view = main_history
        .conversations
        .iter()
        .find(|view| view.id == ids[0])
        .unwrap();
    assert_eq!(
        serde_json::to_value(main_history_view).unwrap(),
        serde_json::to_value(&scoped_history.conversations[0]).unwrap()
    );

    let recipientless = session.client.recipientless_compose_draft().unwrap();
    let (empty, _) = session
        .snapshot_scoped(
            &recipientless.conversation_id.to_string(),
            None,
            crate::head(),
            None,
            Default::default(),
        )
        .unwrap();
    assert_eq!(empty.conversations.len(), 1);
    assert!(empty.conversations[0].recipientless_draft);
}

#[tokio::test]
async fn merged_source_is_rejected_by_session_and_redirected_by_composer() {
    use crate::{load_state_for_window, secure_store::MemoryStore, AppState};
    use peppy_client_core::ConversationId;
    use std::sync::Arc;

    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let first = ConversationId::new();
    let second = ConversationId::new();
    for id in [first, second] {
        session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: Some(id),
                sender_address: "+14155552671".into(),
                body: "merged".into(),
                provider_message_id: Some(uuid::Uuid::new_v4().to_string()),
                imported: false,
            })
            .unwrap();
    }
    for _ in 0..1000 {
        if !session.client.converge_conversations(16).unwrap() {
            break;
        }
    }
    let (source, target) = if first.to_string() < second.to_string() {
        (second, first)
    } else {
        (first, second)
    };
    let source = source.to_string();
    let target = target.to_string();
    assert_eq!(
        session
            .snapshot_scoped(&source, None, crate::head(), None, Default::default())
            .err()
            .unwrap()
            .code,
        "not-found"
    );
    let state = AppState::new(
        fixture.dir.path().to_path_buf(),
        Arc::new(MemoryStore::default()),
        Arc::new(|| {}),
    );
    let (snapshot, _) = load_state_for_window(
        &state,
        &format!("composer-{source}"),
        session,
        Some(source.clone()),
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(snapshot.conversations.len(), 1);
    assert_eq!(snapshot.conversations[0].id, target);
    assert_eq!(
        serde_json::to_value(snapshot.requested_redirect).unwrap(),
        serde_json::json!({"from": source, "to": target})
    );
}
