use crate::tests::{fixture_at, input, open, PHRASE};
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
    assert!(snapshot.conversations[0].draft_only);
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
