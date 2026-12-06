//! Local search over network messages: hits carry the network message id and conversation id, are
//! paged with the carrier stream's keyset cursor, and leave the index when deleted (ADR A10, B3).
mod common;

use common::*;
use peppy_client_core::LocalSearchRequest;
use peppy_client_core::networks::payload::{
    NetworkConversation, NetworkConversationKind, NetworkDirection, NetworkMessage,
    NetworkMessageUpdate, NetworkParticipant, NetworkPlaceholder, NetworkReaction,
    NetworkReactions, network_conversation_id, network_message_id,
};
use peppy_client_core::{
    LocalSearchHit, MessageWindowRequest, NetworkConversationSource, SearchKind,
};
use tempfile::TempDir;
use uuid::Uuid;

fn conversation(account: &str, remote: &str, title: &str) -> NetworkConversation {
    NetworkConversation {
        conversation_id: network_conversation_id("whatsapp", account, remote),
        network: "whatsapp".into(),
        account_id: account.into(),
        remote_ref: remote.into(),
        kind: NetworkConversationKind::Direct,
        title: title.into(),
        participants: Vec::new(),
        ephemeral_timer_s: None,
        updated_at_ms: 20,
    }
}

fn message(
    conversation: &NetworkConversation,
    remote_id: &str,
    body: &str,
    sent_at_ms: i64,
) -> NetworkMessage {
    NetworkMessage {
        message_id: network_message_id(
            &conversation.network,
            &conversation.account_id,
            &conversation.remote_ref,
            remote_id,
        ),
        conversation_id: conversation.conversation_id,
        conversation_ref: conversation.remote_ref.clone(),
        network: conversation.network.clone(),
        account_id: conversation.account_id.clone(),
        remote_id: remote_id.into(),
        request_id: None,
        direction: NetworkDirection::Incoming,
        sender_ref: "alice".into(),
        sender_name: Some("Alice".into()),
        body: body.into(),
        reply_to_remote_id: None,
        sent_at_ms,
        attachments: Vec::new(),
        placeholder: NetworkPlaceholder::None,
        imported: false,
    }
}

fn search(
    client: &peppy_client_core::Client,
    query: &str,
    cursor: Option<String>,
) -> peppy_client_core::LocalSearchPage {
    client
        .search_local(LocalSearchRequest {
            query: query.into(),
            kind: Some(SearchKind::Message),
            cursor,
            limit: Some(1),
        })
        .unwrap()
}

fn network_message_hits(page: &peppy_client_core::LocalSearchPage) -> Vec<(String, String)> {
    page.items
        .iter()
        .filter_map(|hit| match hit {
            LocalSearchHit::Message {
                conversation_id,
                message_id,
                ..
            } => Some((conversation_id.clone(), message_id.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn carrier_only_search_pages_without_network_rows_or_counts() {
    let dir = TempDir::new().unwrap();
    let (_desktop, connector, _server) = connected_pair(&dir);
    let conv = conversation("acct", "hidden", "needle network");
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    for n in 0..3 {
        connector
            .capture_network_message(message(&conv, &format!("n{n}"), "needle", 100 + n))
            .unwrap();
    }
    for n in 0..2 {
        connector
            .capture_incoming(peppy_client_core::IncomingSms {
                conversation_id: None,
                sender_address: format!("+1555555010{n}"),
                body: "needle".into(),
                provider_message_id: Some(format!("carrier-{n}")),
                imported: false,
            })
            .unwrap();
    }
    assert!(
        !connector
            .search_local(LocalSearchRequest {
                query: "needle network".into(),
                kind: Some(SearchKind::Conversation),
                cursor: None,
                limit: Some(1)
            })
            .unwrap()
            .network_sources
            .is_empty()
    );
    let request = |cursor| LocalSearchRequest {
        query: "needle".into(),
        kind: Some(SearchKind::Message),
        cursor,
        limit: Some(1),
    };
    let first = connector
        .search_local_with_networks(request(None), false)
        .unwrap();
    assert_eq!(first.items.len(), 1);
    assert!(first.network_sources.is_empty());
    assert!(first.has_more.message);
    assert!(
        first
            .next_cursor
            .as_deref()
            .unwrap()
            .starts_with("carrier:")
    );
    let direct = connector.search_local(request(None)).unwrap();
    assert!(
        !direct
            .next_cursor
            .as_deref()
            .unwrap()
            .starts_with("carrier:")
    );
    assert!(
        connector
            .search_local_with_networks(request(direct.next_cursor), false)
            .is_err()
    );
    let mut renamed = conv.clone();
    renamed.title = "hidden renamed".into();
    renamed.updated_at_ms += 1;
    connector.capture_network_conversation(renamed).unwrap();
    let second = connector
        .search_local_with_networks(request(first.next_cursor.clone()), false)
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert!(second.network_sources.is_empty());
    assert!(!second.has_more.message);
    assert!(second.next_cursor.is_none());
    let network = connector
        .search_local_with_networks(
            LocalSearchRequest {
                query: "needle network".into(),
                kind: Some(SearchKind::Conversation),
                cursor: None,
                limit: Some(1),
            },
            false,
        )
        .unwrap();
    assert!(network.items.is_empty());
    assert!(!network.has_more.conversation);
    assert!(
        connector
            .search_local_with_networks(request(first.next_cursor), true)
            .is_err()
    );
}

#[test]
fn network_messages_are_found_paged_and_dropped_when_deleted() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector_cfg = config(&dir, "connector", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let mut server = Server::default();
    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    let conv = conversation("acct", "chat", "Alice");
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    let older = message(&conv, "m1", "lamp post older", 10);
    let newer = message(&conv, "m2", "lamp post newer", 20);
    connector.capture_network_message(older.clone()).unwrap();
    connector.capture_network_message(newer.clone()).unwrap();

    let first = search(&connector, "lamp", None);
    assert_eq!(
        network_message_hits(&first),
        vec![(
            conv.conversation_id.to_string(),
            newer.message_id.to_string()
        )]
    );
    assert!(first.has_more.message);
    let second = search(&connector, "lamp", first.next_cursor.clone());
    assert_eq!(
        network_message_hits(&second),
        vec![(
            conv.conversation_id.to_string(),
            older.message_id.to_string()
        )]
    );
    assert!(!second.has_more.message);

    connector
        .capture_network_message_update(NetworkMessageUpdate {
            message_id: newer.message_id,
            body: None,
            deleted: true,
            attachments: Vec::new(),
            updated_at_ms: 100,
        })
        .unwrap();
    let after_delete = search(&connector, "lamp", None);
    assert_eq!(
        network_message_hits(&after_delete),
        vec![(
            conv.conversation_id.to_string(),
            older.message_id.to_string()
        )]
    );
}

fn connected_pair(dir: &TempDir) -> (peppy_client_core::Client, peppy_client_core::Client, Server) {
    let vault = Vault::new();
    let desktop_cfg = config(dir, "desktop", &vault);
    let connector_cfg = config(dir, "connector", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let mut server = Server::default();
    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    (desktop, connector, server)
}

#[test]
fn network_conversations_are_found_by_title_with_their_source() {
    let dir = TempDir::new().unwrap();
    let (_desktop, connector, _server) = connected_pair(&dir);
    let conv = conversation("acct", "chat", "Alice");
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    let page = connector
        .search_local(LocalSearchRequest {
            query: "alice".into(),
            kind: Some(SearchKind::Conversation),
            cursor: None,
            limit: None,
        })
        .unwrap();
    let id = conv.conversation_id.to_string();
    assert!(matches!(
        page.items.as_slice(),
        [LocalSearchHit::Conversation { conversation_id, .. }] if conversation_id == &id
    ));
    assert_eq!(
        page.network_sources,
        vec![NetworkConversationSource {
            conversation_id: id,
            network: "whatsapp".into(),
            account_id: "acct".into(),
            account_state: None,
            account_label: None,
        }]
    );
}

#[test]
fn network_windows_load_around_and_older_in_order() {
    let dir = TempDir::new().unwrap();
    let (_desktop, connector, _server) = connected_pair(&dir);
    let conv = conversation("acct", "chat", "Alice");
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    let a = message(&conv, "a", "a", 10);
    let b = message(&conv, "b", "b", 20);
    let c = message(&conv, "c", "c", 30);
    for m in [a.clone(), b.clone(), c.clone()] {
        connector.capture_network_message(m).unwrap();
    }
    let bodies = |window: &peppy_client_core::MessageWindow| -> Vec<String> {
        assert!(window.messages.is_empty(), "carrier list stays empty");
        window
            .network_messages
            .iter()
            .map(|m| m.body.clone())
            .collect()
    };
    let around = connector
        .load_message_window(MessageWindowRequest::Around {
            conversation_id: conv.conversation_id.to_string(),
            message_id: b.message_id.to_string(),
        })
        .unwrap();
    assert_eq!(bodies(&around), vec!["a", "b", "c"]);
    assert!(!around.has_older && !around.has_newer);
    let older = connector
        .load_message_window(MessageWindowRequest::Older {
            conversation_id: conv.conversation_id.to_string(),
            message_id: c.message_id.to_string(),
        })
        .unwrap();
    assert_eq!(bodies(&older), vec!["a", "b"]);
    assert!(!older.has_older && older.has_newer);
    let unknown = connector.load_message_window(MessageWindowRequest::Around {
        conversation_id: conv.conversation_id.to_string(),
        message_id: Uuid::new_v4().to_string(),
    });
    assert!(matches!(unknown, Err(peppy_client_core::Error::NotFound)));
}

#[test]
fn network_messages_carry_reactions_and_reply_targets() {
    let dir = TempDir::new().unwrap();
    let (_desktop, connector, _server) = connected_pair(&dir);
    let conv = conversation("acct", "chat", "Alice");
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    let a = message(&conv, "m1", "first", 10);
    let mut b = message(&conv, "m2", "second", 20);
    b.reply_to_remote_id = Some("m1".into());
    connector.capture_network_message(a.clone()).unwrap();
    connector.capture_network_message(b.clone()).unwrap();
    connector
        .capture_network_reactions(NetworkReactions {
            message_id: b.message_id,
            reactions: vec![NetworkReaction {
                sender_ref: "bob".into(),
                sender_name: None,
                emoji: "👍".into(),
            }],
            observed_at_ms: 40,
        })
        .unwrap();
    let page = connector
        .network_messages_page(conv.conversation_id, None, 10)
        .unwrap();
    let newest = &page[0];
    assert_eq!(newest.message_id, b.message_id);
    assert_eq!(newest.reactions.len(), 1);
    assert_eq!(newest.reactions[0].emoji, "👍");
    let target = connector
        .network_reply_target(conv.conversation_id, "m1")
        .unwrap();
    assert!(target.available);
    assert_eq!(target.message_id, a.message_id);
    assert_eq!(target.body.as_deref(), Some("first"));
    assert_eq!(target.sender_ref.as_deref(), Some("alice"));
    assert_eq!(target.sender_name.as_deref(), Some("Alice"));
    assert_eq!(target.direction, Some(NetworkDirection::Incoming));
    let missing = connector
        .network_reply_target(conv.conversation_id, "gone")
        .unwrap();
    assert!(!missing.available);
    assert_eq!(missing.body, None);
    assert_eq!(
        missing.message_id,
        network_message_id("whatsapp", "acct", "chat", "gone")
    );
}

#[test]
fn conversation_rows_carry_a_preview_and_their_group() {
    let dir = TempDir::new().unwrap();
    let (_desktop, connector, _server) = connected_pair(&dir);
    let mut group = conversation("acct", "group-1", "Friends");
    group.kind = NetworkConversationKind::Group;
    group.participants = vec![NetworkParticipant {
        reference: "bob@s".into(),
        name: Some("Bob".into()),
    }];
    connector
        .capture_network_conversation(group.clone())
        .unwrap();
    connector
        .capture_network_message(message(&group, "m1", "first", 10))
        .unwrap();
    connector
        .capture_network_message(message(&group, "m2", "latest", 30))
        .unwrap();
    let rows = connector.network_conversations().unwrap();
    let row = rows
        .iter()
        .find(|row| row.conversation_id == group.conversation_id)
        .unwrap();
    assert_eq!(row.preview.as_deref(), Some("latest"));
    assert_eq!(row.kind, NetworkConversationKind::Group);
    assert_eq!(row.participants, group.participants);
}

#[test]
fn renaming_a_network_conversation_under_a_cursor_refuses_the_next_page() {
    let dir = TempDir::new().unwrap();
    let (_desktop, connector, _server) = connected_pair(&dir);
    let first = conversation("acct", "chat-1", "Alice One");
    let mut second = conversation("acct", "chat-2", "Alice Two");
    second.updated_at_ms = 30;
    connector
        .capture_network_conversation(first.clone())
        .unwrap();
    connector
        .capture_network_conversation(second.clone())
        .unwrap();
    let conversation_search = |cursor: Option<String>| LocalSearchRequest {
        query: "alice".into(),
        kind: Some(SearchKind::Conversation),
        cursor,
        limit: Some(1),
    };
    let page = connector.search_local(conversation_search(None)).unwrap();
    let cursor = page.next_cursor.clone().expect("a second page exists");
    let renamed = match page.items.as_slice() {
        [
            LocalSearchHit::Conversation {
                conversation_id, ..
            },
        ] => conversation_id.clone(),
        other => panic!("one conversation hit expected, got {other:?}"),
    };
    let target = [first, second]
        .into_iter()
        .find(|conv| conv.conversation_id.to_string() == renamed)
        .unwrap();
    let mut rename = target.clone();
    rename.title = "Bob".into();
    rename.updated_at_ms = 100;
    connector.capture_network_conversation(rename).unwrap();
    let next = connector.search_local(conversation_search(Some(cursor)));
    assert!(
        matches!(
            next,
            Err(peppy_client_core::Error::InvalidRequest("search cursor"))
        ),
        "stale cursor must be refused, not an empty page: {next:?}"
    );
}
