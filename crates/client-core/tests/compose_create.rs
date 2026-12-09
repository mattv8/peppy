//! Atomic initial compose-draft creation and reuse.

use crate::common::*;
use std::fs;
use tempfile::TempDir;

const PEER: &str = "+14155552671";

#[test]
fn recipient_move_does_not_shadow_authoritative_conversation_merge() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let config = config(&dir, "client", &vault);
    let client = unlocked(&config, &vault);
    let a = client
        .capture_incoming(incoming("a", "merge-source"))
        .unwrap()
        .conversation_id;
    let draft_a = client
        .begin_compose_intent(a, vec![ADDRESS.into()])
        .unwrap();
    let mut message_b = incoming("b", "merge-target");
    message_b.conversation_id = Some(ConversationId::new());
    message_b.sender_address = PEER.into();
    let b = client.capture_incoming(message_b).unwrap().conversation_id;
    client.create_compose_draft(Some(b)).unwrap();
    let c = client
        .save_new_compose_draft(update("", &["+14155552672"], vec![]))
        .unwrap();
    let conn = database(&config);
    conn.execute(
        "UPDATE messages SET effective_conversation_id=? WHERE conversation_id=?",
        [b.to_string(), a.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
        [a.to_string(), b.to_string()],
    )
    .unwrap();
    let moved = client
        .save_compose_draft(
            draft_a.draft_id,
            draft_a.revision,
            update("moved", &["+14155552672"], vec![]),
        )
        .unwrap();
    assert_eq!(moved.conversation_id, c.conversation_id);
    assert_eq!(client.conversation_redirect(a).unwrap(), Some(b));
}

fn database(config: &ClientConfig) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(&config.database_path).unwrap();
    conn.execute_batch("PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\"; PRAGMA cipher_compatibility = 4;").unwrap();
    conn
}

#[test]
fn returning_to_original_conversation_removes_self_forward_but_keeps_draft_redirects() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let config = config(&dir, "client", &vault);
    let client = unlocked(&config, &vault);
    let a = client
        .save_new_compose_draft(update("a", &[ADDRESS], vec![]))
        .unwrap();
    let b = client
        .save_new_compose_draft(update("", &[PEER], vec![]))
        .unwrap();
    let moved = client
        .save_compose_draft(a.draft_id, a.revision, update("a", &[PEER], vec![]))
        .unwrap();
    assert_eq!(moved.draft_id, b.draft_id);
    let history = client
        .capture_incoming(incoming("history", "cycle"))
        .unwrap();
    database(&config)
        .execute(
            "UPDATE messages SET effective_conversation_id=? WHERE conversation_id=?",
            [
                a.conversation_id.to_string(),
                history.conversation_id.to_string(),
            ],
        )
        .unwrap();
    let returned = client
        .end_compose_intent(moved.draft_id, moved.revision, Some(a.conversation_id))
        .unwrap();
    assert_eq!(
        client.conversation_redirect(a.conversation_id).unwrap(),
        None
    );
    assert_eq!(
        client.conversation_redirect(b.conversation_id).unwrap(),
        Some(a.conversation_id)
    );
    assert_eq!(
        client.compose_draft_redirect(a.draft_id).unwrap(),
        Some(returned.clone())
    );
    assert_eq!(
        client.compose_draft_redirect(b.draft_id).unwrap(),
        Some(returned)
    );
}

#[test]
fn compose_intent_uses_effective_history_and_rejects_merged_ids() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let config = config(&dir, "client", &vault);
    let client = unlocked(&config, &vault);
    let old = client
        .capture_incoming(incoming("history", "merge"))
        .unwrap()
        .conversation_id;
    let target = ConversationId::new();
    let conn = database(&config);
    conn.execute(
        "UPDATE messages SET effective_conversation_id=? WHERE conversation_id=?",
        [target.to_string(), old.to_string()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
        [old.to_string(), target.to_string()],
    )
    .unwrap();
    let draft = client
        .begin_compose_intent(target, vec![ADDRESS.into()])
        .unwrap();
    assert!(matches!(
        client.begin_compose_intent(old, vec![ADDRESS.into()]),
        Err(Error::InvalidRequest(_))
    ));
    assert!(
        client
            .end_compose_intent(draft.draft_id, draft.revision, None)
            .is_ok()
    );
    let source = client
        .save_new_compose_draft(update("source", &[PEER], vec![]))
        .unwrap();
    assert!(matches!(
        client.end_compose_intent(source.draft_id, source.revision, Some(old)),
        Err(Error::InvalidRequest(_))
    ));
    conn.execute(
        "INSERT INTO conversation_merges(source_id,target_id) VALUES(?,?)",
        [source.conversation_id.to_string(), target.to_string()],
    )
    .unwrap();
    assert!(matches!(
        client.end_compose_intent(source.draft_id, source.revision, None),
        Err(Error::InvalidRequest(_))
    ));
    assert!(matches!(
        client.end_compose_intent(source.draft_id, source.revision, Some(target)),
        Err(Error::InvalidRequest(_))
    ));
    conn.execute(
        "DELETE FROM conversation_merges WHERE source_id=?",
        [source.conversation_id.to_string()],
    )
    .unwrap();
    let returned = client
        .end_compose_intent(source.draft_id, source.revision, Some(target))
        .unwrap();
    assert_eq!(returned.conversation_id, target);
}

#[test]
fn return_merges_existing_origin_and_syncs_destination_and_discard() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "client", &vault), &vault);
    let origin = client
        .capture_incoming(incoming("history", "sync-return"))
        .unwrap()
        .conversation_id;
    let original = client.create_compose_draft(Some(origin)).unwrap();
    let original = client
        .save_compose_draft(
            original.draft_id,
            original.revision,
            update("origin", &[], vec![]),
        )
        .unwrap();
    let source = client
        .save_new_compose_draft(update("source", &[PEER], vec![]))
        .unwrap();
    let push = client
        .pending_draft_pushes()
        .unwrap()
        .into_iter()
        .find(|push| push.draft_id == source.draft_id)
        .unwrap();
    client
        .record_draft_push(
            source.draft_id,
            push.revision_id,
            DraftPushOutcome::Accepted {
                branch_id: uuid::Uuid::new_v4(),
                expires_at_ms: 1000,
                conflict: false,
            },
        )
        .unwrap();
    let before = client
        .pending_draft_pushes()
        .unwrap()
        .into_iter()
        .find(|push| push.draft_id == original.draft_id)
        .unwrap()
        .revision_id;
    let result = client
        .end_compose_intent(source.draft_id, source.revision, Some(origin))
        .unwrap();
    assert_eq!(result.draft_id, original.draft_id);
    assert_eq!(result.text, "origin\n\nsource");
    assert!(result.recipients.is_empty());
    assert!(
        client
            .pending_draft_discards()
            .unwrap()
            .contains(&source.draft_id)
    );
    let after = client
        .pending_draft_pushes()
        .unwrap()
        .into_iter()
        .find(|push| push.draft_id == result.draft_id)
        .unwrap()
        .revision_id;
    assert_ne!(before, after);
}

#[test]
fn compose_intent_can_open_end_and_return_a_fork() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "client", &vault), &vault);
    let origin = client
        .capture_incoming(incoming("history", "intent-history"))
        .unwrap()
        .conversation_id;
    let media = attachment(&client, &dir);
    let reply = client.create_compose_draft(Some(origin)).unwrap();
    let mut payload = update("kept", &[], vec![media]);
    payload.group_name = Some("Group".into());
    payload.route = Some(GatewayRoute::Carrier {
        gateway_device_id: DeviceId::new(),
        subscription_id: "1".into(),
    });
    let reply = client
        .save_compose_draft(reply.draft_id, reply.revision, payload.clone())
        .unwrap();
    let opened = client
        .begin_compose_intent(origin, vec![ADDRESS.into()])
        .unwrap();
    assert_eq!(opened.text, reply.text);
    assert_eq!(opened.attachment_ids, reply.attachment_ids);
    assert_eq!(opened.route, reply.route);
    assert_eq!(opened.group_name.as_deref(), Some("Group"));
    assert_eq!(opened.recipients, vec![ADDRESS]);
    assert_eq!(opened.revision, reply.revision + 1);
    assert_eq!(
        client
            .begin_compose_intent(origin, vec![ADDRESS.into()])
            .unwrap(),
        opened
    );
    assert!(matches!(
        client.end_compose_intent(opened.draft_id, opened.revision + 1, None),
        Err(Error::StaleDraft { .. })
    ));
    let second = ConversationId::new();
    let mut second_message = incoming("other", "intent-other");
    second_message.conversation_id = Some(second);
    second_message.sender_address = PEER.into();
    client.capture_incoming(second_message).unwrap();
    assert!(matches!(
        client.end_compose_intent(opened.draft_id, opened.revision, Some(second)),
        Err(Error::InvalidRequest(_))
    ));
    let pending_before = client.pending_draft_pushes().unwrap();
    let ended = client
        .end_compose_intent(opened.draft_id, opened.revision, None)
        .unwrap();
    assert_eq!(ended.revision, opened.revision);
    assert_eq!(ended.recipients, opened.recipients);
    assert_eq!(client.pending_draft_pushes().unwrap(), pending_before);
    assert_eq!(ended.text, reply.text);
    assert_eq!(ended.attachment_ids, reply.attachment_ids);
    assert!(!client.compose_draft_is_new(ended.draft_id).unwrap());
    assert_eq!(
        client
            .end_compose_intent(ended.draft_id, ended.revision, None)
            .unwrap(),
        ended
    );
    let saved = client
        .save_compose_draft(ended.draft_id, ended.revision, payload)
        .unwrap();
    assert_eq!(saved.conversation_id, origin);
    let reopened = client
        .begin_compose_intent(origin, vec![ADDRESS.into()])
        .unwrap();
    let mut fork_update = update("kept", &[ADDRESS, PEER], vec![media]);
    fork_update.route = reply.route.clone();
    let fork = client
        .save_compose_draft(reopened.draft_id, reopened.revision, fork_update)
        .unwrap();
    assert_ne!(fork.conversation_id, origin);
    assert!(matches!(
        client.end_compose_intent(fork.draft_id, fork.revision, Some(ConversationId::new())),
        Err(Error::InvalidRequest(_))
    ));
    assert!(matches!(
        client.end_compose_intent(fork.draft_id, fork.revision, None),
        Err(Error::InvalidRequest(_))
    ));
    let returned = client
        .end_compose_intent(fork.draft_id, fork.revision, Some(origin))
        .unwrap();
    assert_eq!(returned.conversation_id, origin);
    assert_eq!(returned.text, "kept");
    assert_eq!(returned.attachment_ids, vec![media]);
    assert_eq!(returned.route, reply.route);
    assert!(returned.recipients.is_empty());
    assert!(!client.compose_draft_is_new(returned.draft_id).unwrap());
    assert!(matches!(
        client.end_compose_intent(fork.draft_id, fork.revision, None),
        Err(Error::DraftMoved { .. })
    ));
    assert_eq!(
        client.compose_draft_redirect(fork.draft_id).unwrap(),
        Some(returned.clone())
    );
    assert!(matches!(
        client.end_compose_intent(returned.draft_id, returned.revision, Some(origin)),
        Err(Error::InvalidRequest(_))
    ));
}

#[test]
fn compose_intent_validates_history_and_recipients_and_creates_a_draft() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "client", &vault), &vault);
    let origin = client
        .capture_incoming(incoming("history", "intent-validation"))
        .unwrap()
        .conversation_id;
    for recipients in [vec![], vec![ADDRESS.into(); 21], vec!["".into()]] {
        assert!(matches!(
            client.begin_compose_intent(origin, recipients),
            Err(Error::InvalidRequest(_))
        ));
    }
    let historyless = client
        .save_new_compose_draft(update("draft", &[PEER], vec![]))
        .unwrap();
    assert!(matches!(
        client.begin_compose_intent(historyless.conversation_id, vec![ADDRESS.into()]),
        Err(Error::InvalidRequest(_))
    ));
    assert!(matches!(
        client.end_compose_intent(DraftId::new(), 0, None),
        Err(Error::NotFound)
    ));
    let draft = client
        .begin_compose_intent(origin, vec![ADDRESS.into()])
        .unwrap();
    assert_eq!(draft.revision, 0);
    assert!(client.compose_draft_is_new(draft.draft_id).unwrap());
}

fn update(
    text: &str,
    recipients: &[&str],
    attachment_ids: Vec<AttachmentId>,
) -> ComposeDraftUpdate {
    ComposeDraftUpdate {
        group_name: None,
        text: text.into(),
        recipients: recipients
            .iter()
            .map(|recipient| (*recipient).into())
            .collect(),
        attachment_ids,
        route: None,
    }
}

fn attachment(client: &Client, dir: &TempDir) -> AttachmentId {
    let path = dir.path().join("draft.png");
    fs::write(&path, b"draft attachment").unwrap();
    client
        .prepare_attachment(&path, "image/png", "draft.png")
        .unwrap()
        .attachment_id
}

#[test]
fn blank_open_reuses_a_revised_recipientless_draft() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "client", &vault), &vault);

    let created = client
        .save_new_compose_draft(update("kept", &[], vec![]))
        .unwrap();
    let opened = client
        .save_new_compose_draft(ComposeDraftUpdate::default())
        .unwrap();

    assert_eq!(opened, created);
}

#[test]
fn recipientless_attachment_draft_is_not_bypassed_or_overwritten() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "client", &vault), &vault);
    let media = attachment(&client, &dir);

    let existing = client
        .save_new_compose_draft(update("", &[], vec![media]))
        .unwrap();
    assert_eq!(
        client
            .save_new_compose_draft(ComposeDraftUpdate::default())
            .unwrap(),
        existing
    );
    assert!(matches!(
        client.save_new_compose_draft(update("new", &[], vec![])),
        Err(Error::DraftMoved { draft_id, conversation_id, current_revision })
            if draft_id == existing.draft_id
                && conversation_id == existing.conversation_id
                && current_revision == existing.revision
    ));
    assert_eq!(
        client.compose_draft(existing.draft_id).unwrap().unwrap(),
        existing
    );
}

#[test]
fn invalid_initial_input_leaves_no_draft_row() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "client", &vault), &vault);

    for invalid in [
        update(&"x".repeat(64 * 1024 + 1), &[], vec![]),
        update("", &vec![PEER; 21], vec![]),
        update("", &[""], vec![]),
    ] {
        assert!(matches!(
            client.save_new_compose_draft(invalid),
            Err(Error::InvalidRequest(_))
        ));
        assert!(client.compose_drafts().unwrap().is_empty());
    }

    assert!(matches!(
        client.save_new_compose_draft(ComposeDraftUpdate {
            group_name: None,
            route: Some(GatewayRoute::Carrier {
                gateway_device_id: DeviceId::new(),
                subscription_id: "x".repeat(513),
            }),
            ..Default::default()
        }),
        Err(Error::InvalidRequest("subscription id"))
    ));
    assert!(client.compose_drafts().unwrap().is_empty());
}

#[test]
fn preset_recipients_resolve_history_without_a_recipientless_row() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "client", &vault), &vault);
    let history = client
        .capture_incoming(incoming("history", "history-1"))
        .unwrap();

    let draft = client
        .save_new_compose_draft(update("initial", &[ADDRESS], vec![]))
        .unwrap();

    assert_eq!(draft.conversation_id, history.conversation_id);
    assert_eq!(draft.text, "initial");
    assert_eq!(client.compose_drafts().unwrap(), vec![draft.clone()]);
    assert!(client.compose_draft_is_new(draft.draft_id).unwrap());
}

#[test]
fn blank_preset_reply_adopts_new_compose_intent_before_group_fork() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "client", &vault), &vault);
    let history = client
        .capture_incoming(incoming("history", "history-1"))
        .unwrap();
    let reply = client
        .create_compose_draft(Some(history.conversation_id))
        .unwrap();
    let reply = client
        .save_compose_draft(
            reply.draft_id,
            reply.revision,
            update("retained", &[ADDRESS], vec![]),
        )
        .unwrap();

    let opened = client
        .save_new_compose_draft(update("", &[ADDRESS], vec![]))
        .unwrap();

    assert_eq!(opened.draft_id, reply.draft_id);
    assert_eq!(opened.conversation_id, history.conversation_id);
    assert_eq!(opened.text, "retained");
    assert_eq!(opened.recipients, vec![ADDRESS]);
    assert_eq!(opened.revision, reply.revision + 1);
    assert!(client.compose_draft_is_new(opened.draft_id).unwrap());

    let group = client
        .save_compose_draft(
            opened.draft_id,
            opened.revision,
            update("group", &[ADDRESS, PEER], vec![]),
        )
        .unwrap();
    assert_ne!(group.conversation_id, history.conversation_id);
    assert_eq!(client.messages(history.conversation_id).unwrap().len(), 1);
}

#[test]
fn preset_existing_content_returns_its_recovery_identity() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "client", &vault), &vault);
    let existing = client
        .save_new_compose_draft(update("stored", &[PEER], vec![]))
        .unwrap();

    assert_eq!(
        client
            .save_new_compose_draft(update("", &[PEER], vec![]))
            .unwrap(),
        existing
    );
    assert!(matches!(
        client.save_new_compose_draft(update("submitted", &[PEER], vec![])),
        Err(Error::DraftMoved { draft_id, conversation_id, current_revision })
            if draft_id == existing.draft_id
                && conversation_id == existing.conversation_id
                && current_revision == existing.revision
    ));
    assert_eq!(
        client.compose_draft(existing.draft_id).unwrap().unwrap(),
        existing
    );
}
