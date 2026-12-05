//! Network conversation records: the v66 upgrade, producer authorization, LWW ordering, watermarks,
//! capability publication, decoder revision 16, compaction, search triggers, network media and the
//! produce/query APIs (ADR rev 2 and rev 3). Apply-only rules that a produce API cannot forge are
//! unit-tested in `networks/apply.rs`.
mod common;

use common::*;
use peppy_client_core::networks::payload::{
    NetworkAccountStatus, NetworkAttachment, NetworkAttachmentState, NetworkConversation,
    NetworkConversationKind, NetworkDirection, NetworkMessage, NetworkMessageUpdate,
    NetworkPlaceholder, NetworkReactions, network_conversation_id, network_message_id,
};
use peppy_domain::MessageId;
use rusqlite::Connection;
use tempfile::TempDir;
use uuid::Uuid;

fn raw(path: &std::path::Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    connection
        .execute_batch(&format!(
            "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
        ))
        .unwrap();
    connection
}

fn conversation(
    account: &str,
    remote: &str,
    title: &str,
    updated_at_ms: i64,
) -> NetworkConversation {
    NetworkConversation {
        conversation_id: network_conversation_id("whatsapp", account, remote),
        network: "whatsapp".into(),
        account_id: account.into(),
        remote_ref: remote.into(),
        kind: NetworkConversationKind::Direct,
        title: title.into(),
        participants: Vec::new(),
        ephemeral_timer_s: None,
        updated_at_ms,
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

#[test]
fn version_66_database_opens_migrates_to_67_and_keeps_its_data() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "v66", &vault);
    drop(unlocked(&cfg, &vault));
    {
        let connection = raw(&cfg.database_path);
        connection
            .execute_batch(
                "DROP TABLE network_media_local; DROP TABLE network_send_attempts;
                 DROP TABLE network_send_requests; DROP TABLE network_read_watermarks;
                 DROP TABLE network_reactions; DROP TABLE network_messages;
                 DROP TABLE network_conversations; DROP TABLE network_accounts;
                 DROP TABLE network_connector_registrations; DROP TABLE network_capabilities;
                 UPDATE schema_meta SET version=66;
                 INSERT INTO metadata(k,v) VALUES('fixture_marker','kept')
                   ON CONFLICT(k) DO UPDATE SET v='kept';",
            )
            .unwrap();
    }
    drop(unlocked(&cfg, &vault));
    let connection = raw(&cfg.database_path);
    let version: i64 = connection
        .query_row("SELECT version FROM schema_meta", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 67);
    let marker: String = connection
        .query_row(
            "SELECT v FROM metadata WHERE k='fixture_marker'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(marker, "kept");
    for table in [
        "network_messages",
        "network_connector_registrations",
        "network_media_local",
        "network_send_requests",
    ] {
        let exists: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert!(exists, "{table} missing after migration");
    }
}

#[test]
fn registered_connector_records_reach_a_peer_and_duplicates_are_ignored() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector_cfg = config(&dir, "connector", &vault);
    let peer_cfg = config(&dir, "peer", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let peer = unlocked(&peer_cfg, &vault);
    let mut server = Server::default();

    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);

    assert!(
        connector
            .publish_network_account_state(
                "whatsapp",
                "acct",
                "Me",
                NetworkAccountStatus::Connected,
                10
            )
            .unwrap()
    );
    let conv = conversation("acct", "chat", "Alice", 20);
    assert!(
        connector
            .capture_network_conversation(conv.clone())
            .unwrap()
    );
    let inbound = message(&conv, "m1", "hi", 30);
    assert!(connector.capture_network_message(inbound.clone()).unwrap());
    assert!(!connector.capture_network_message(inbound.clone()).unwrap());
    server.upload(&connector);
    server.sync(&peer);

    let conversations = peer.network_conversations().unwrap();
    assert_eq!(conversations.len(), 1);
    assert_eq!(conversations[0].title, "Alice");
    assert_eq!(conversations[0].unread_count, 1);
    let page = peer
        .network_messages_page(conv.conversation_id, None, 10)
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].body, "hi");
    assert_eq!(page[0].message_id, inbound.message_id);
}

#[test]
fn only_registered_connectors_can_produce_and_self_registration_is_refused() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let stranger_cfg = config(&dir, "stranger", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let stranger = unlocked(&stranger_cfg, &vault);
    assert!(
        desktop
            .register_network_connector(desktop_cfg.device_id, vec!["whatsapp".into()], false)
            .is_err()
    );
    let conv = conversation("acct", "chat", "Alice", 20);
    assert!(stranger.capture_network_conversation(conv.clone()).is_err());
    assert!(
        stranger
            .publish_network_account_state(
                "whatsapp",
                "acct",
                "Me",
                NetworkAccountStatus::Connected,
                1
            )
            .is_err()
    );
}

#[test]
fn revocation_stops_new_records_but_keeps_accepted_history() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector_cfg = config(&dir, "connector", &vault);
    let peer_cfg = config(&dir, "peer", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let peer = unlocked(&peer_cfg, &vault);
    let mut server = Server::default();

    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    let conv = conversation("acct", "chat", "Alice", 20);
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    server.upload(&connector);
    server.sync(&peer);
    assert_eq!(peer.network_conversations().unwrap().len(), 1);

    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], true)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    assert!(
        connector
            .capture_network_message(message(&conv, "m2", "after revoke", 40))
            .is_err()
    );
    server.sync(&peer);
    assert_eq!(peer.network_conversations().unwrap().len(), 1);
}

#[test]
fn conversation_lww_orders_by_timestamp_across_devices() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let first_cfg = config(&dir, "first", &vault);
    let second_cfg = config(&dir, "second", &vault);
    let peer_cfg = config(&dir, "peer", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let first = unlocked(&first_cfg, &vault);
    let second = unlocked(&second_cfg, &vault);
    let peer = unlocked(&peer_cfg, &vault);
    let mut server = Server::default();

    desktop
        .register_network_connector(first_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    desktop
        .register_network_connector(second_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&first);
    server.sync(&second);

    assert!(
        first
            .capture_network_conversation(conversation("acct", "chat", "Old", 10))
            .unwrap()
    );
    server.upload(&first);
    server.sync(&second);
    assert!(
        !second
            .capture_network_conversation(conversation("acct", "chat", "Stale", 5))
            .unwrap()
    );
    assert!(
        second
            .capture_network_conversation(conversation("acct", "chat", "New", 20))
            .unwrap()
    );
    server.upload(&second);
    server.sync(&peer);
    assert_eq!(peer.network_conversations().unwrap()[0].title, "New");
}

#[test]
fn read_watermark_only_moves_forward_and_names_a_message_of_its_conversation() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector_cfg = config(&dir, "connector", &vault);
    let peer_cfg = config(&dir, "peer", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let peer = unlocked(&peer_cfg, &vault);
    let mut server = Server::default();

    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    let conv = conversation("acct", "chat", "Alice", 20);
    let first = message(&conv, "m1", "hi", 30);
    let second = message(&conv, "m2", "again", 40);
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    connector.capture_network_message(first.clone()).unwrap();
    connector.capture_network_message(second.clone()).unwrap();
    server.upload(&connector);
    server.sync(&peer);

    // The peer is not the registrant, so its journal holds the registration and its messages.
    assert!(
        peer.set_network_read_watermark(conv.conversation_id, second.message_id)
            .unwrap()
    );
    assert!(
        !peer
            .set_network_read_watermark(conv.conversation_id, second.message_id)
            .unwrap()
    );
    assert!(
        !peer
            .set_network_read_watermark(conv.conversation_id, first.message_id)
            .unwrap()
    );
    assert!(
        peer.set_network_read_watermark(conv.conversation_id, MessageId::new())
            .is_err()
    );
    connector
        .capture_network_message(message(&conv, "m3", "later", 50))
        .unwrap();
    server.upload(&connector);
    server.sync(&peer);
    // The watermark covers m1 and m2 only; m3 is unread.
    assert_eq!(peer.network_conversations().unwrap()[0].unread_count, 1);
}

#[test]
fn message_updates_are_last_writer_wins_and_deletion_is_a_tombstone() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector_cfg = config(&dir, "connector", &vault);
    let peer_cfg = config(&dir, "peer", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let peer = unlocked(&peer_cfg, &vault);
    let mut server = Server::default();

    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    let conv = conversation("acct", "chat", "Alice", 20);
    let inbound = message(&conv, "m1", "hi", 30);
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    connector.capture_network_message(inbound.clone()).unwrap();
    let edit = |at: i64, body: &str| NetworkMessageUpdate {
        message_id: inbound.message_id,
        body: Some(body.into()),
        deleted: false,
        attachments: Vec::new(),
        updated_at_ms: at,
    };
    assert!(
        connector
            .capture_network_message_update(edit(100, "edited"))
            .unwrap()
    );
    assert!(
        !connector
            .capture_network_message_update(edit(50, "older"))
            .unwrap()
    );
    server.upload(&connector);
    server.sync(&peer);
    let page = peer
        .network_messages_page(conv.conversation_id, None, 10)
        .unwrap();
    assert_eq!(page[0].body, "edited");
    assert!(page[0].edited);

    assert!(
        connector
            .capture_network_message_update(NetworkMessageUpdate {
                message_id: inbound.message_id,
                body: None,
                deleted: true,
                attachments: Vec::new(),
                updated_at_ms: 200,
            })
            .unwrap()
    );
    assert!(
        !connector
            .capture_network_message_update(edit(300, "back"))
            .unwrap()
    );
    server.upload(&connector);
    server.sync(&peer);
    let page = peer
        .network_messages_page(conv.conversation_id, None, 10)
        .unwrap();
    assert!(page[0].deleted);
    assert_eq!(page[0].body, "");
}

#[test]
fn reactions_are_full_set_last_writer_wins() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let connector_cfg = config(&dir, "connector", &vault);
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let mut server = Server::default();
    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    let conv = conversation("acct", "chat", "Alice", 20);
    let inbound = message(&conv, "m1", "hi", 30);
    connector.capture_network_conversation(conv).unwrap();
    connector.capture_network_message(inbound.clone()).unwrap();
    let set = |observed: i64| NetworkReactions {
        message_id: inbound.message_id,
        reactions: Vec::new(),
        observed_at_ms: observed,
    };
    assert!(connector.capture_network_reactions(set(5)).unwrap());
    assert!(!connector.capture_network_reactions(set(4)).unwrap());
}

#[test]
fn capability_publishes_once_per_epoch_without_a_host_call() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "solo", &vault);
    // Raw unlock: `unlocked()` settles the setup capability, and this test counts it.
    let unlock_raw = |cfg: &ClientConfig| {
        let client = open(cfg);
        client
            .unlock(&vault.profile, &vault.header, PASSPHRASE)
            .unwrap();
        connect(&client);
        client
    };
    let client = unlock_raw(&cfg);
    let count = |client: &Client| {
        decrypted_outbox(client, &vault)
            .iter()
            .filter(|value| value["kind"] == "network_records_capability")
            .count()
    };
    assert_eq!(count(&client), 1);
    drop(client);
    let reopened = unlock_raw(&cfg);
    assert_eq!(count(&reopened), 1);
    assert!(reopened.network_capability_status(&[]).unwrap().is_ready());
    let stranger = DeviceId::new();
    assert_eq!(
        reopened
            .network_capability_status(&[stranger])
            .unwrap()
            .waiting_devices,
        vec![stranger]
    );
}

#[test]
fn decoder_revision_16_requeues_unknown_network_records() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector_cfg = config(&dir, "connector", &vault);
    let peer_cfg = config(&dir, "peer", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let peer = unlocked(&peer_cfg, &vault);
    let mut server = Server::default();
    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    let conv = conversation("acct", "chat", "Alice", 20);
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    server.upload(&connector);
    server.sync(&peer);
    drop(peer);

    {
        // An older decoder consumed every network record as an unknown kind.
        let connection = raw(&peer_cfg.database_path);
        connection
            .execute_batch(
                "UPDATE journal SET status='applied', reason='unknown_kind';
                 DELETE FROM network_conversations; DELETE FROM network_connector_registrations;
                 UPDATE metadata SET v='15' WHERE k='decoder_revision:1';",
            )
            .unwrap();
    }
    let peer = unlocked(&peer_cfg, &vault);
    peer.apply_pending(100).unwrap();
    assert_eq!(peer.network_conversations().unwrap().len(), 1);
    let connection = raw(&peer_cfg.database_path);
    let revision: String = connection
        .query_row(
            "SELECT v FROM metadata WHERE k='decoder_revision:1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(revision, "16");
}

#[test]
fn network_records_compact_and_messages_do_not() {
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
    let conv = conversation("acct", "chat", "Alice", 20);
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    connector
        .capture_network_conversation(conversation("acct", "chat", "Alice 2", 21))
        .unwrap();
    connector
        .capture_network_message(message(&conv, "m1", "hi", 30))
        .unwrap();
    let envelopes = connector.pending_outbox().unwrap();
    let kinds = decrypted_outbox(&connector, &vault);
    let conversations: Vec<_> = envelopes
        .iter()
        .zip(&kinds)
        .filter(|(_, value)| value["kind"] == "network_conversation")
        .map(|(envelope, _)| envelope.compaction.clone())
        .collect();
    assert_eq!(conversations.len(), 2);
    assert!(conversations[0].is_some());
    let second = conversations[1]
        .as_ref()
        .expect("second conversation is compactable");
    assert_eq!(second.supersedes.len(), 1);
    let messages: Vec<_> = envelopes
        .iter()
        .zip(&kinds)
        .filter(|(_, value)| value["kind"] == "network_message")
        .map(|(envelope, _)| envelope.compaction.clone())
        .collect();
    assert_eq!(messages, vec![None]);
    let registrations: Vec<_> = envelopes
        .iter()
        .zip(&kinds)
        .filter(|(_, value)| value["kind"] == "network_connector_registered")
        .map(|(envelope, _)| envelope.compaction.clone())
        .collect();
    assert!(registrations.is_empty());
}

#[test]
fn network_messages_are_indexed_with_negative_rowids_and_removed_on_delete() {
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
    let conv = conversation("acct", "chat", "Alice", 20);
    let inbound = message(&conv, "m1", "lamp post", 30);
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    connector.capture_network_message(inbound.clone()).unwrap();
    let connection = raw(&connector_cfg.database_path);
    let local_order: i64 = connection
        .query_row(
            "SELECT local_order FROM network_messages WHERE message_id=?",
            [inbound.message_id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let hits = |connection: &Connection| -> Vec<i64> {
        connection
            .prepare("SELECT rowid FROM local_search_fts WHERE local_search_fts MATCH 'lamp'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(hits(&connection), vec![-local_order]);
    connector
        .capture_network_message_update(NetworkMessageUpdate {
            message_id: inbound.message_id,
            body: None,
            deleted: true,
            attachments: Vec::new(),
            updated_at_ms: 100,
        })
        .unwrap();
    assert!(hits(&connection).is_empty());
}

#[test]
fn network_media_is_uploaded_then_published_as_available() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector_cfg = config(&dir, "connector", &vault);
    let peer_cfg = config(&dir, "peer", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let peer = unlocked(&peer_cfg, &vault);
    let mut server = Server::default();
    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    let conv = conversation("acct", "chat", "Alice", 20);
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    let mut inbound = message(&conv, "m1", "photo", 30);
    inbound.attachments = vec![NetworkAttachment {
        slot: 0,
        attachment: None,
        media_type: "image/png".into(),
        name: "pic.png".into(),
        byte_size: 5,
        state: NetworkAttachmentState::Pending,
    }];
    connector.capture_network_message(inbound.clone()).unwrap();

    let info = connector
        .prepare_attachment_from_bytes(b"hello", "image/png", "pic.png")
        .unwrap();
    connector
        .link_network_media(inbound.message_id, 0, info.attachment_id)
        .unwrap();
    let pending = |client: &Client| {
        client
            .pending_uploads()
            .unwrap()
            .iter()
            .any(|object| object.attachment_id == info.attachment_id)
    };
    assert!(pending(&connector));
    connector
        .mark_attachment_uploaded(info.attachment_id, &Uuid::new_v4().to_string())
        .unwrap();
    assert!(!pending(&connector));
    assert!(
        connector
            .capture_network_media_available(inbound.message_id, 0)
            .unwrap()
    );
    server.upload(&connector);
    server.sync(&peer);
    let page = peer
        .network_messages_page(conv.conversation_id, None, 10)
        .unwrap();
    let attachment = &page[0].attachments[0];
    assert_eq!(attachment.state, NetworkAttachmentState::Available);
    assert_eq!(
        attachment.attachment_id.as_deref(),
        Some(info.attachment_id.to_string().as_str())
    );
}

#[test]
fn messages_page_newest_first_with_a_keyset_cursor() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector_cfg = config(&dir, "connector", &vault);
    let peer_cfg = config(&dir, "peer", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let peer = unlocked(&peer_cfg, &vault);
    let mut server = Server::default();
    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    let conv = conversation("acct", "chat", "Alice", 20);
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    for (remote, sent) in [("a", 10), ("b", 20), ("c", 30)] {
        connector
            .capture_network_message(message(&conv, remote, remote, sent))
            .unwrap();
    }
    server.upload(&connector);
    server.sync(&peer);
    let first = peer
        .network_messages_page(conv.conversation_id, None, 2)
        .unwrap();
    let bodies: Vec<_> = first.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, vec!["c", "b"]);
    let last = first.last().unwrap();
    let second = peer
        .network_messages_page(
            conv.conversation_id,
            Some((last.sent_at_ms, last.local_order)),
            2,
        )
        .unwrap();
    assert_eq!(
        second.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
        vec!["a"]
    );
}

#[test]
fn a_locally_queued_registration_never_authorizes_before_it_is_journaled() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector_cfg = config(&dir, "connector", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    let journaled: i64 = raw(&desktop_cfg.database_path)
        .query_row(
            "SELECT COUNT(*) FROM network_connector_registrations",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        journaled, 0,
        "a local registration is not applied before the journal"
    );
    let conv = conversation("acct", "chat", "Alice", 20);
    assert!(connector.capture_network_conversation(conv).is_err());
}

#[test]
fn produce_refuses_timestamps_more_than_five_minutes_ahead() {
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
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let six_minutes = 6 * 60 * 1000;
    let conv = conversation("acct", "chat", "Alice", now + six_minutes);
    assert!(connector.capture_network_conversation(conv).is_err());
    let ok = conversation("acct", "chat", "Alice", now + 60_000);
    assert!(connector.capture_network_conversation(ok).unwrap());
}

#[test]
fn activating_an_epoch_schedules_its_capability_without_reopening() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "rotate", &vault);
    let client = unlocked(&cfg, &vault);
    let next = Vault::epoch(vault.id, 2);
    client
        .unlock(&next.profile, &next.header, PASSPHRASE)
        .unwrap();
    client.activate_epoch(2).unwrap();
    assert!(!client.network_capability_status(&[]).unwrap().is_ready());
    while client.recover_decoder_page(100).unwrap().is_some() {}
    assert!(client.network_capability_status(&[]).unwrap().is_ready());
}

#[test]
fn a_registration_under_an_earlier_epoch_authorizes_records_already_quarantined() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let next = Vault::epoch(vault.id, 2);
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector_cfg = config(&dir, "connector", &vault);
    let peer_cfg = config(&dir, "peer", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    let mut server = Server::default();
    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    connector
        .unlock(&next.profile, &next.header, PASSPHRASE)
        .unwrap();
    connector.activate_epoch(2).unwrap();
    while connector.recover_decoder_page(100).unwrap().is_some() {}
    let conv = conversation("acct", "chat", "Alice", 20);
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    server.upload(&connector);

    // The peer holds only epoch 2 at first, so the epoch-1 registration cannot be read yet.
    let peer = open(&peer_cfg);
    peer.unlock(&next.profile, &next.header, PASSPHRASE)
        .unwrap();
    connect(&peer);
    server.sync(&peer);
    assert!(peer.network_conversations().unwrap().is_empty());

    peer.unlock(&vault.profile, &vault.header, PASSPHRASE)
        .unwrap();
    while peer.recover_decoder_page(100).unwrap().is_some() {}
    peer.apply_pending(100).unwrap();
    peer.apply_pending(100).unwrap();
    assert_eq!(peer.network_conversations().unwrap().len(), 1);
}

#[test]
fn the_registering_device_authorizes_its_connectors_records_after_its_own_echo() {
    // C9: a device's own network_connector_registered is journaled when its echo arrives.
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
    server.sync(&desktop); // the registrant's own echo
    server.sync(&connector);
    let conv = conversation("acct", "chat", "Alice", 20);
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    connector
        .capture_network_message(message(&conv, "m1", "hi", 30))
        .unwrap();
    server.upload(&connector);
    server.sync(&desktop);
    assert_eq!(desktop.network_conversations().unwrap().len(), 1);
    assert_eq!(
        desktop
            .network_messages_page(conv.conversation_id, None, 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn first_unlock_seals_at_most_one_batch_and_the_backlog_drains_by_explicit_batches() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "budget", &vault);
    let client = open(&cfg);
    for n in 0..300 {
        client
            .capture_incoming(incoming("locked", &format!("bulk-{n}")))
            .unwrap();
    }
    client
        .unlock(&vault.profile, &vault.header, PASSPHRASE)
        .unwrap();
    // The capability is enqueued by the post-recovery step, not sealed on its own: one batch.
    assert_eq!(client.pending_outbox().unwrap().len(), MAX_SEAL_BATCH);
    let capabilities = |client: &Client| {
        decrypted_outbox(client, &vault)
            .iter()
            .filter(|value| value["kind"] == "network_records_capability")
            .count()
    };
    let first = client.seal_pending_batch(MAX_SEAL_BATCH).unwrap();
    assert!(first <= MAX_SEAL_BATCH);
    assert_eq!(capabilities(&client), 1, "published within the next batch");
    loop {
        let sealed = client.seal_pending_batch(MAX_SEAL_BATCH).unwrap();
        assert!(sealed <= MAX_SEAL_BATCH);
        if sealed == 0 {
            break;
        }
    }
    assert_eq!(client.pending_outbox().unwrap().len(), 301);
    assert_eq!(capabilities(&client), 1);
}

#[test]
fn a_capability_behind_an_older_backlog_is_sealed_in_the_first_post_unlock_batch() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "slot", &vault);
    let client = open(&cfg);
    for n in 0..600 {
        client
            .capture_incoming(incoming("locked", &format!("older-{n}")))
            .unwrap();
    }
    client
        .unlock(&vault.profile, &vault.header, PASSPHRASE)
        .unwrap();
    let sealed = decrypted_outbox(&client, &vault);
    assert!(
        sealed.len() <= MAX_SEAL_BATCH,
        "first post-unlock seal sealed {} rows",
        sealed.len()
    );
    assert_eq!(
        sealed
            .iter()
            .filter(|value| value["kind"] == "network_records_capability")
            .count(),
        1,
        "the owed capability is in the first batch"
    );
}
