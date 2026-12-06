//! Network conversation records: the v66 upgrade, producer authorization, LWW ordering, watermarks,
//! capability publication, decoder revision 16, compaction, search triggers, network media and the
//! produce/query APIs (ADR rev 2 and rev 3). Apply-only rules that a produce API cannot forge are
//! unit-tested in `networks/apply.rs`.
mod common;

use common::*;
use peppy_client_core::networks::payload::{
    NetworkAccountStatus, NetworkAttachment, NetworkAttachmentState, NetworkAttachmentUpdate,
    NetworkConversation, NetworkConversationKind, NetworkDirection, NetworkMessage,
    NetworkMessageUpdate, NetworkPlaceholder, NetworkReactions, network_conversation_id,
    network_message_id,
};
use peppy_client_core::networks::store::LinkState;
use peppy_client_core::{
    AttachmentUseKind, AttachmentUseOperationKind, AttachmentUseResponse, AttachmentUseState,
    PendingAttachmentUseOperation,
};
use peppy_domain::{AttachmentId, MessageId};
use rusqlite::{Connection, params};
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
fn version_66_database_opens_migrates_to_68_and_keeps_its_data() {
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
    assert_eq!(version, 68);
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
fn refused_registration_discard_preserves_other_outbox_rows() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "discard-registration", &vault);
    let client = open(&cfg);
    client
        .unlock(&vault.profile, &vault.header, PASSPHRASE)
        .unwrap();
    let ordinary = client.pending_outbox().unwrap()[0].envelope_id;
    client
        .register_network_connector(
            config(&dir, "connector-discard", &vault).device_id,
            vec!["whatsapp".into()],
            false,
        )
        .unwrap();
    let registration = client
        .pending_outbox()
        .unwrap()
        .into_iter()
        .find(|e| e.owner_only)
        .unwrap()
        .envelope_id;
    assert!(
        client
            .discard_refused_connector_registration(ordinary)
            .is_err()
    );
    client
        .discard_refused_connector_registration(registration)
        .unwrap();
    client
        .discard_refused_connector_registration(registration)
        .unwrap();
    assert_eq!(
        client
            .pending_outbox()
            .unwrap()
            .iter()
            .map(|e| e.envelope_id)
            .collect::<Vec<_>>(),
        vec![ordinary]
    );
    client
        .register_network_connector(
            config(&dir, "connector-acknowledged", &vault).device_id,
            vec!["whatsapp".into()],
            false,
        )
        .unwrap();
    let acknowledged = client
        .pending_outbox()
        .unwrap()
        .into_iter()
        .find(|e| e.owner_only)
        .unwrap()
        .envelope_id;
    client.ack_outbox(acknowledged).unwrap();
    client
        .discard_refused_connector_registration(acknowledged)
        .unwrap();
    let state: String = raw(&cfg.database_path)
        .query_row(
            "SELECT state FROM outbox WHERE envelope_id=?",
            [acknowledged.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "acknowledged");
}

#[test]
fn registration_requires_authenticated_owner_marker() {
    use peppy_crypto::{
        EncryptedEnvelope, KeyPurpose, decrypt, derive_purpose_key, derive_root_key, encrypt,
    };

    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let owner_cfg = config(&dir, "owner-marker", &vault);
    let peer_cfg = config(&dir, "owner-marker-peer", &vault);
    let connector_cfg = config(&dir, "owner-marker-connector", &vault);
    let owner = unlocked(&owner_cfg, &vault);
    let peer = unlocked(&peer_cfg, &vault);
    owner
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    let marked = owner.pending_outbox().unwrap().into_iter().next().unwrap();
    assert!(marked.owner_only);

    let root = derive_root_key(PASSPHRASE, &vault.profile).unwrap();
    let key = derive_purpose_key(&root, &vault.profile, KeyPurpose::Event).unwrap();
    let (nonce, ciphertext) = marked.ciphertext.split_at(24);
    let plaintext = decrypt(
        &key,
        &marked.aad_bytes().unwrap(),
        &EncryptedEnvelope {
            nonce: nonce.try_into().unwrap(),
            ciphertext: ciphertext.to_vec(),
        },
    )
    .unwrap();
    let mut legacy = marked.clone();
    legacy.owner_only = false;
    let encrypted = encrypt(&key, &legacy.aad_bytes().unwrap(), &plaintext).unwrap();
    legacy.ciphertext = [encrypted.nonce.as_slice(), encrypted.ciphertext.as_slice()].concat();
    let server = Server { log: vec![legacy] };
    let report = server.sync(&peer);
    assert_eq!(report.quarantined, 1);
    assert!(
        peer.registered_network_connector_networks(connector_cfg.device_id)
            .unwrap()
            .is_empty()
    );

    let other = unlocked(&config(&dir, "owner-marker-other", &vault), &vault);
    let report = Server { log: vec![marked] }.sync(&other);
    assert_eq!(report.applied, 1);
    assert_eq!(
        other
            .registered_network_connector_networks(connector_cfg.device_id)
            .unwrap(),
        vec!["whatsapp"]
    );
}

#[test]
fn registered_connector_networks_read_the_latest_registration() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "desktop", &vault);
    let connector_cfg = config(&dir, "connector", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let mut server = Server::default();

    assert!(
        desktop
            .registered_network_connector_networks(connector_cfg.device_id)
            .unwrap()
            .is_empty()
    );
    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&desktop);
    assert_eq!(
        desktop
            .registered_network_connector_networks(connector_cfg.device_id)
            .unwrap(),
        vec!["whatsapp".to_owned()]
    );

    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], true)
        .unwrap();
    server.upload(&desktop);
    server.sync(&desktop);
    assert!(
        desktop
            .registered_network_connector_networks(connector_cfg.device_id)
            .unwrap()
            .is_empty(),
        "a revoked latest registration reads as no networks"
    );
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
    assert_eq!(revision, "17");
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
    assert!(
        !connector
            .network_attachment_exists(info.attachment_id)
            .unwrap()
    );
    connector
        .link_network_media(inbound.message_id, 0, info.attachment_id)
        .unwrap();
    assert!(
        connector
            .network_attachment_exists(info.attachment_id)
            .unwrap()
    );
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

// Network attachment retention (CORE-FIX-9): a live network reference keeps its MessageHistory use
// registered, and a removed reference releases it on the next preparation pass.

fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// The connector's real media flow: prepare the bytes, link them to one slot of its own message,
/// record the upload and publish the slot as available.
fn publish_available(
    connector: &Client,
    message_id: MessageId,
    slot: u8,
    bytes: &[u8],
) -> AttachmentId {
    let info = connector
        .prepare_attachment_from_bytes(bytes, "image/jpeg", "photo.jpg")
        .unwrap();
    connector
        .link_network_media(message_id, slot, info.attachment_id)
        .unwrap();
    connector
        .mark_attachment_uploaded(info.attachment_id, &Uuid::new_v4().to_string())
        .unwrap();
    assert!(
        connector
            .capture_network_media_available(message_id, slot)
            .unwrap()
    );
    info.attachment_id
}

fn pending_attachment_message(
    conversation: &NetworkConversation,
    remote_id: &str,
    slot: u8,
    bytes: &[u8],
) -> NetworkMessage {
    let mut message = message(conversation, remote_id, "", 30);
    message.attachments = vec![NetworkAttachment {
        slot,
        attachment: None,
        media_type: "image/jpeg".into(),
        name: "photo.jpg".into(),
        byte_size: bytes.len() as u64,
        state: NetworkAttachmentState::Pending,
    }];
    message
}

/// Answers every pending registration as the server would, and returns the pass that produced them.
fn register_pending_uses(client: &Client) -> Vec<PendingAttachmentUseOperation> {
    let operations = client.prepare_attachment_retention_operations(10).unwrap();
    for operation in operations
        .iter()
        .filter(|operation| operation.operation == AttachmentUseOperationKind::Register)
    {
        client
            .apply_attachment_retention_response(&AttachmentUseResponse {
                use_id: operation.use_id,
                attachment_id: operation.attachment_id,
                device_id: operation.device_id,
                kind: operation.kind,
                state: AttachmentUseState::Registered,
            })
            .unwrap();
    }
    operations
}

fn released_use_for(
    operations: &[PendingAttachmentUseOperation],
    attachment: AttachmentId,
) -> bool {
    operations.iter().any(|operation| {
        operation.operation == AttachmentUseOperationKind::Release
            && operation.attachment_id == attachment
    })
}

fn history_use_for(
    operations: &[PendingAttachmentUseOperation],
    attachment: AttachmentId,
) -> PendingAttachmentUseOperation {
    operations
        .iter()
        .find(|operation| {
            operation.attachment_id == attachment
                && operation.kind == AttachmentUseKind::MessageHistory
        })
        .cloned()
        .unwrap()
}

struct RetentionRig {
    _dir: TempDir,
    vault: Vault,
    connector_cfg: ClientConfig,
    connector: Client,
    reader: Client,
    server: Server,
    conversation: NetworkConversation,
}

fn retention_rig() -> RetentionRig {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "retention-desktop", &vault);
    let connector_cfg = config(&dir, "retention-connector", &vault);
    let reader_cfg = config(&dir, "retention-reader", &vault);
    let desktop = unlocked(&desktop_cfg, &vault);
    let connector = unlocked(&connector_cfg, &vault);
    connector
        .configure_attachment_retention_protocol(true)
        .unwrap();
    connector.mark_attachment_retention_reconciled().unwrap();
    let reader = unlocked(&reader_cfg, &vault);
    let mut server = Server::default();
    desktop
        .register_network_connector(connector_cfg.device_id, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&connector);
    let conversation = conversation("acct", "chat", "Alice", 20);
    connector
        .capture_network_conversation(conversation.clone())
        .unwrap();
    RetentionRig {
        _dir: dir,
        vault,
        connector_cfg,
        connector,
        reader,
        server,
        conversation,
    }
}

#[test]
fn an_available_network_attachment_survives_registration_and_reaches_the_reader() {
    let mut rig = retention_rig();
    let bytes = b"\xff\xd8 retained";
    let first = pending_attachment_message(&rig.conversation, "m1", 0, bytes);
    rig.connector
        .capture_network_message(first.clone())
        .unwrap();
    let attachment = publish_available(&rig.connector, first.message_id, 0, bytes);

    let registered = register_pending_uses(&rig.connector);
    let history = history_use_for(&registered, attachment);
    let later = rig
        .connector
        .prepare_attachment_retention_operations(10)
        .unwrap();
    assert!(
        !released_use_for(&later, attachment),
        "a live network reference must not release its use on the next pass"
    );
    assert!(
        !later
            .iter()
            .any(|operation| operation.use_id == history.use_id
                && operation.operation == AttachmentUseOperationKind::Release)
    );

    rig.server.upload(&rig.connector);
    rig.server.sync(&rig.reader);
    let page = rig
        .reader
        .network_messages_page(rig.conversation.conversation_id, None, 10)
        .unwrap();
    assert_eq!(
        page[0].attachments[0].state,
        NetworkAttachmentState::Available
    );
    assert_eq!(
        page[0].attachments[0].attachment_id.as_deref(),
        Some(attachment.to_string().as_str())
    );
}

#[test]
fn deleting_a_network_message_releases_its_attachment_on_the_next_pass() {
    let rig = retention_rig();
    let bytes = b"\xff\xd8 deleted";
    let first = pending_attachment_message(&rig.conversation, "m1", 0, bytes);
    rig.connector
        .capture_network_message(first.clone())
        .unwrap();
    let attachment = publish_available(&rig.connector, first.message_id, 0, bytes);
    register_pending_uses(&rig.connector);
    let live = rig
        .connector
        .prepare_attachment_retention_operations(10)
        .unwrap();
    assert!(
        !released_use_for(&live, attachment),
        "a live attachment is not released before its reference is removed"
    );

    rig.connector
        .capture_network_message_update(NetworkMessageUpdate {
            message_id: first.message_id,
            body: None,
            deleted: true,
            attachments: Vec::new(),
            updated_at_ms: wall_ms(),
        })
        .unwrap();
    let operations = rig
        .connector
        .prepare_attachment_retention_operations(10)
        .unwrap();
    assert!(
        released_use_for(&operations, attachment),
        "the deleted message's attachment is released by the next pass"
    );
}

#[test]
fn replacing_a_slot_attachment_releases_the_old_one_and_keeps_the_new_one() {
    let rig = retention_rig();
    let old_bytes = b"\xff\xd8 old";
    let new_bytes = b"\xff\xd8 new";
    let first = pending_attachment_message(&rig.conversation, "m1", 0, old_bytes);
    rig.connector
        .capture_network_message(first.clone())
        .unwrap();
    let old = publish_available(&rig.connector, first.message_id, 0, old_bytes);
    register_pending_uses(&rig.connector);
    let live = rig
        .connector
        .prepare_attachment_retention_operations(10)
        .unwrap();
    assert!(
        !released_use_for(&live, old),
        "the attachment named by the slot is not released before it is replaced"
    );

    let new = publish_available(&rig.connector, first.message_id, 0, new_bytes);
    let operations = register_pending_uses(&rig.connector);
    assert!(
        released_use_for(&operations, old),
        "the replaced attachment becomes a candidate and is released"
    );
    assert!(
        !released_use_for(&operations, new),
        "the attachment now named by the slot stays live"
    );
    assert_ne!(old, new);
}

#[test]
fn the_network_reference_relation_is_backfilled_from_live_rows_on_open() {
    let rig = retention_rig();
    let live_bytes = b"\xff\xd8 live";
    let live = pending_attachment_message(&rig.conversation, "m1", 0, live_bytes);
    rig.connector.capture_network_message(live.clone()).unwrap();
    let attachment = publish_available(&rig.connector, live.message_id, 0, live_bytes);
    let gone_bytes = b"\xff\xd8 gone";
    let gone = pending_attachment_message(&rig.conversation, "m2", 0, gone_bytes);
    rig.connector.capture_network_message(gone.clone()).unwrap();
    publish_available(&rig.connector, gone.message_id, 0, gone_bytes);
    rig.connector
        .capture_network_message_update(NetworkMessageUpdate {
            message_id: gone.message_id,
            body: None,
            deleted: true,
            attachments: Vec::new(),
            updated_at_ms: wall_ms(),
        })
        .unwrap();

    let path = rig.connector_cfg.database_path.clone();
    {
        let db = raw(&path);
        let rows: i64 = db
            .query_row("SELECT COUNT(*) FROM network_attachment_refs", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            rows, 1,
            "the live row is referenced and the tombstone is not"
        );
        db.execute_batch(
            "DELETE FROM network_attachment_refs;
             DELETE FROM metadata WHERE k='network_attachment_refs_seeded';",
        )
        .unwrap();
    }
    drop(rig.connector);
    let connector = unlocked(&rig.connector_cfg, &rig.vault);
    let db = raw(&path);
    let refs: Vec<(String, i64, String)> = db
        .prepare("SELECT message_id,slot,attachment_id FROM network_attachment_refs")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        refs,
        vec![(live.message_id.to_string(), 0, attachment.to_string())]
    );
    drop(connector);
}

// CORE-FIX-10: recoverable media boundaries (link, slot state, idempotent capture, abandon) and the
// carrier/network cross-reference for one attachment.

#[test]
fn media_link_reports_the_prepared_link_and_whether_it_is_uploaded() {
    let rig = retention_rig();
    let bytes = b"\xff\xd8 link";
    let first = pending_attachment_message(&rig.conversation, "m1", 0, bytes);
    rig.connector
        .capture_network_message(first.clone())
        .unwrap();
    assert_eq!(
        rig.connector
            .network_media_link(first.message_id, 0)
            .unwrap(),
        None
    );
    let info = rig
        .connector
        .prepare_attachment_from_bytes(bytes, "image/jpeg", "photo.jpg")
        .unwrap();
    rig.connector
        .link_network_media(first.message_id, 0, info.attachment_id)
        .unwrap();
    assert_eq!(
        rig.connector
            .network_media_link(first.message_id, 0)
            .unwrap(),
        Some((info.attachment_id, false))
    );
    rig.connector
        .mark_attachment_uploaded(info.attachment_id, &Uuid::new_v4().to_string())
        .unwrap();
    assert_eq!(
        rig.connector
            .network_media_link(first.message_id, 0)
            .unwrap(),
        Some((info.attachment_id, true))
    );
    assert_eq!(
        rig.connector
            .network_media_link(first.message_id, 4)
            .unwrap(),
        None,
        "an unlinked slot has no link"
    );
}

#[test]
fn overflow_does_not_supersede_a_later_provider_edit() {
    let rig = retention_rig();
    let message = pending_attachment_message(&rig.conversation, "edit-after-overflow", 0, b"photo");
    rig.connector
        .capture_network_message(message.clone())
        .unwrap();
    rig.connector
        .capture_network_media_overflow(message.message_id, 0)
        .unwrap();
    let changed = rig
        .connector
        .capture_network_message_update(NetworkMessageUpdate {
            message_id: message.message_id,
            body: Some("edited".into()),
            deleted: false,
            attachments: vec![],
            updated_at_ms: 31,
        })
        .unwrap();
    assert!(changed);
    let page = rig
        .connector
        .network_messages_page(rig.conversation.conversation_id, None, 10)
        .unwrap();
    assert_eq!(page[0].body, "edited");
}

#[test]
fn overflow_settlement_preserves_linked_available_and_terminal_slots() {
    let rig = retention_rig();
    let bytes = b"\xff\xd8 overflow";
    let linked = pending_attachment_message(&rig.conversation, "linked", 0, bytes);
    rig.connector
        .capture_network_message(linked.clone())
        .unwrap();
    let info = rig
        .connector
        .prepare_attachment_from_bytes(bytes, "image/jpeg", "photo.jpg")
        .unwrap();
    rig.connector
        .link_network_media(linked.message_id, 0, info.attachment_id)
        .unwrap();
    assert!(
        rig.connector
            .capture_network_media_overflow(linked.message_id, 0)
            .is_err()
    );
    assert_eq!(
        rig.connector
            .network_attachment_slot_state(linked.message_id, 0)
            .unwrap(),
        Some(NetworkAttachmentState::Pending)
    );
    rig.connector
        .mark_attachment_uploaded(info.attachment_id, &Uuid::new_v4().to_string())
        .unwrap();
    rig.connector
        .capture_network_media_available(linked.message_id, 0)
        .unwrap();
    rig.connector
        .capture_network_media_overflow(linked.message_id, 0)
        .unwrap();
    assert_eq!(
        rig.connector
            .network_attachment_slot_state(linked.message_id, 0)
            .unwrap(),
        Some(NetworkAttachmentState::Available)
    );

    let failed = pending_attachment_message(&rig.conversation, "failed", 0, bytes);
    rig.connector
        .capture_network_message(failed.clone())
        .unwrap();
    rig.connector
        .capture_network_media_overflow(MessageId::new(), 0)
        .unwrap();
    rig.connector
        .capture_network_media_overflow(failed.message_id, 3)
        .unwrap();
    rig.connector
        .capture_network_media_overflow(failed.message_id, 0)
        .unwrap();
    rig.connector
        .capture_network_media_overflow(failed.message_id, 0)
        .unwrap();
    assert_eq!(
        rig.connector
            .network_attachment_slot_state(failed.message_id, 0)
            .unwrap(),
        Some(NetworkAttachmentState::Failed)
    );
    let quota = pending_attachment_message(&rig.conversation, "quota", 0, bytes);
    rig.connector
        .capture_network_message(quota.clone())
        .unwrap();
    rig.connector
        .capture_network_message_update(NetworkMessageUpdate {
            message_id: quota.message_id,
            body: None,
            deleted: false,
            attachments: vec![NetworkAttachmentUpdate {
                slot: 0,
                state: NetworkAttachmentState::QuotaFull,
                attachment: None,
            }],
            updated_at_ms: wall_ms(),
        })
        .unwrap();
    rig.connector
        .capture_network_media_overflow(quota.message_id, 0)
        .unwrap();
    assert_eq!(
        rig.connector
            .network_attachment_slot_state(quota.message_id, 0)
            .unwrap(),
        Some(NetworkAttachmentState::QuotaFull)
    );
}

#[test]
fn slot_state_reports_the_projected_slot_and_unknown_targets_are_none() {
    let rig = retention_rig();
    let bytes = b"\xff\xd8 state";
    let first = pending_attachment_message(&rig.conversation, "m1", 0, bytes);
    rig.connector
        .capture_network_message(first.clone())
        .unwrap();
    assert_eq!(
        rig.connector
            .network_attachment_slot_state(first.message_id, 0)
            .unwrap(),
        Some(NetworkAttachmentState::Pending)
    );
    publish_available(&rig.connector, first.message_id, 0, bytes);
    assert_eq!(
        rig.connector
            .network_attachment_slot_state(first.message_id, 0)
            .unwrap(),
        Some(NetworkAttachmentState::Available)
    );
    assert_eq!(
        rig.connector
            .network_attachment_slot_state(first.message_id, 9)
            .unwrap(),
        None,
        "an unknown slot is None"
    );
    assert_eq!(
        rig.connector
            .network_attachment_slot_state(MessageId::new(), 0)
            .unwrap(),
        None,
        "an unknown message is None"
    );
}

#[test]
fn capture_available_is_idempotent_and_writes_nothing_for_the_same_attachment() {
    let rig = retention_rig();
    let bytes = b"\xff\xd8 idempotent";
    let first = pending_attachment_message(&rig.conversation, "m1", 0, bytes);
    rig.connector
        .capture_network_message(first.clone())
        .unwrap();
    publish_available(&rig.connector, first.message_id, 0, bytes);
    let before = rig.connector.pending_outbox_count().unwrap();
    assert!(
        !rig.connector
            .capture_network_media_available(first.message_id, 0)
            .unwrap(),
        "an already available slot with the same attachment is a no-change"
    );
    assert_eq!(
        rig.connector.pending_outbox_count().unwrap(),
        before,
        "no event is written for the redelivered publication"
    );
}

#[test]
fn abandon_releases_an_unuploaded_link_and_keeps_an_uploaded_attachment() {
    let rig = retention_rig();
    let unuploaded_bytes = b"\xff\xd8 abandon";
    let unuploaded = pending_attachment_message(&rig.conversation, "m1", 0, unuploaded_bytes);
    rig.connector
        .capture_network_message(unuploaded.clone())
        .unwrap();
    let info = rig
        .connector
        .prepare_attachment_from_bytes(unuploaded_bytes, "image/jpeg", "photo.jpg")
        .unwrap();
    rig.connector
        .link_network_media(unuploaded.message_id, 0, info.attachment_id)
        .unwrap();
    rig.connector
        .abandon_network_media(unuploaded.message_id, 0)
        .unwrap();
    assert_eq!(
        rig.connector
            .network_media_link(unuploaded.message_id, 0)
            .unwrap(),
        None
    );
    assert!(
        matches!(
            rig.connector.attachment_info(info.attachment_id),
            Err(Error::NotFound)
        ),
        "an unuploaded, unreferenced prepared attachment is discarded"
    );
    rig.connector
        .abandon_network_media(unuploaded.message_id, 0)
        .unwrap();

    let uploaded_bytes = b"\xff\xd8 kept";
    let uploaded = pending_attachment_message(&rig.conversation, "m2", 0, uploaded_bytes);
    rig.connector
        .capture_network_message(uploaded.clone())
        .unwrap();
    let kept = rig
        .connector
        .prepare_attachment_from_bytes(uploaded_bytes, "image/jpeg", "photo.jpg")
        .unwrap();
    rig.connector
        .link_network_media(uploaded.message_id, 0, kept.attachment_id)
        .unwrap();
    rig.connector
        .mark_attachment_uploaded(kept.attachment_id, &Uuid::new_v4().to_string())
        .unwrap();
    rig.connector
        .abandon_network_media(uploaded.message_id, 0)
        .unwrap();
    assert_eq!(
        rig.connector
            .network_media_link(uploaded.message_id, 0)
            .unwrap(),
        None
    );
    assert_eq!(
        rig.connector
            .attachment_info(kept.attachment_id)
            .unwrap()
            .state,
        AttachmentState::Uploaded,
        "an uploaded attachment is kept after its link is abandoned"
    );
}

#[test]
fn a_carrier_and_a_network_reference_release_only_after_the_last_one_goes() {
    let rig = retention_rig();
    let network_first_bytes = b"\xff\xd8 network first";
    let carrier_first_bytes = b"\xff\xd8 carrier first";
    let network_first = pending_attachment_message(&rig.conversation, "m1", 0, network_first_bytes);
    rig.connector
        .capture_network_message(network_first.clone())
        .unwrap();
    let network_first_attachment = publish_available(
        &rig.connector,
        network_first.message_id,
        0,
        network_first_bytes,
    );
    let carrier_first = pending_attachment_message(&rig.conversation, "m2", 0, carrier_first_bytes);
    rig.connector
        .capture_network_message(carrier_first.clone())
        .unwrap();
    let carrier_first_attachment = publish_available(
        &rig.connector,
        carrier_first.message_id,
        0,
        carrier_first_bytes,
    );
    register_pending_uses(&rig.connector);

    // Each attachment is also a carrier row, as a message attachment or thumbnail would hold it.
    let network_first_carrier = Uuid::new_v4().to_string();
    let carrier_first_carrier = Uuid::new_v4().to_string();
    let db = raw(&rig.connector_cfg.database_path);
    for (carrier, attachment) in [
        (&network_first_carrier, network_first_attachment),
        (&carrier_first_carrier, carrier_first_attachment),
    ] {
        db.execute(
            "INSERT INTO message_attachments(message_id,position,attachment_id) VALUES(?,0,?)",
            params![carrier, attachment.to_string()],
        )
        .unwrap();
    }

    // Network first: the network reference goes; the carrier row keeps the use live.
    rig.connector
        .capture_network_message_update(NetworkMessageUpdate {
            message_id: network_first.message_id,
            body: None,
            deleted: true,
            attachments: Vec::new(),
            updated_at_ms: wall_ms(),
        })
        .unwrap();
    let operations = rig
        .connector
        .prepare_attachment_retention_operations(10)
        .unwrap();
    assert!(
        !released_use_for(&operations, network_first_attachment),
        "the carrier row still references it, so the network removal alone does not release"
    );

    // Carrier first: the carrier row goes; the network reference keeps the use live.
    db.execute(
        "DELETE FROM message_attachments WHERE message_id=? AND attachment_id=?",
        params![carrier_first_carrier, carrier_first_attachment.to_string()],
    )
    .unwrap();
    let operations = rig
        .connector
        .prepare_attachment_retention_operations(10)
        .unwrap();
    assert!(
        !released_use_for(&operations, carrier_first_attachment),
        "the network reference still names it, so the carrier removal alone does not release"
    );

    // The last references go: each attachment is released.
    rig.connector
        .capture_network_message_update(NetworkMessageUpdate {
            message_id: carrier_first.message_id,
            body: None,
            deleted: true,
            attachments: Vec::new(),
            updated_at_ms: wall_ms(),
        })
        .unwrap();
    db.execute(
        "DELETE FROM message_attachments WHERE message_id=? AND attachment_id=?",
        params![network_first_carrier, network_first_attachment.to_string()],
    )
    .unwrap();
    let operations = rig
        .connector
        .prepare_attachment_retention_operations(10)
        .unwrap();
    assert!(released_use_for(&operations, network_first_attachment));
    assert!(released_use_for(&operations, carrier_first_attachment));
}

#[test]
fn a_network_referenced_attachment_is_never_discarded() {
    let rig = retention_rig();
    let bytes = b"\xff\xd8 referenced";
    let first = pending_attachment_message(&rig.conversation, "m1", 0, bytes);
    rig.connector
        .capture_network_message(first.clone())
        .unwrap();
    let attachment = publish_available(&rig.connector, first.message_id, 0, bytes);
    assert!(
        !rig.connector
            .discard_unreferenced_attachment(attachment)
            .unwrap(),
        "a live network reference blocks the discard"
    );
    assert_eq!(
        rig.connector.attachment_info(attachment).unwrap().state,
        AttachmentState::Uploaded
    );
}

#[test]
fn media_link_state_reports_the_descriptor_separately_from_the_link() {
    let rig = retention_rig();
    let bytes = b"\xff\xd8 link state";
    let first = pending_attachment_message(&rig.conversation, "m1", 0, bytes);
    rig.connector
        .capture_network_message(first.clone())
        .unwrap();
    assert_eq!(
        rig.connector
            .network_media_link_state(first.message_id, 0)
            .unwrap(),
        None
    );
    let info = rig
        .connector
        .prepare_attachment_from_bytes(bytes, "image/jpeg", "photo.jpg")
        .unwrap();
    rig.connector
        .link_network_media(first.message_id, 0, info.attachment_id)
        .unwrap();
    assert_eq!(
        rig.connector
            .network_media_link_state(first.message_id, 0)
            .unwrap(),
        Some(LinkState {
            attachment_id: info.attachment_id,
            uploaded: false,
            descriptor_present: false,
        })
    );
    rig.connector
        .mark_attachment_uploaded(info.attachment_id, &Uuid::new_v4().to_string())
        .unwrap();
    assert_eq!(
        rig.connector
            .network_media_link_state(first.message_id, 0)
            .unwrap(),
        Some(LinkState {
            attachment_id: info.attachment_id,
            uploaded: true,
            descriptor_present: true,
        })
    );
}

// CORE-FIX-12: a discard retry that must never drop an uploaded or referenced attachment.

#[test]
fn an_uploaded_unpublished_attachment_is_kept_with_its_descriptor_and_ciphertext() {
    let rig = retention_rig();
    let bytes = b"\xff\xd8 uploaded";
    let first = pending_attachment_message(&rig.conversation, "m1", 0, bytes);
    rig.connector
        .capture_network_message(first.clone())
        .unwrap();
    let info = rig
        .connector
        .prepare_attachment_from_bytes(bytes, "image/jpeg", "photo.jpg")
        .unwrap();
    rig.connector
        .link_network_media(first.message_id, 0, info.attachment_id)
        .unwrap();
    rig.connector
        .mark_attachment_uploaded(info.attachment_id, &Uuid::new_v4().to_string())
        .unwrap();
    // Linked and uploaded: the link is a reference, so the discard keeps it.
    assert_eq!(
        rig.connector
            .discard_unuploaded_attachment(info.attachment_id)
            .unwrap(),
        DiscardOutcome::KeptReferenced
    );
    // Uploaded and no longer linked (the abandon path keeps an uploaded attachment): KeptUploaded.
    rig.connector
        .abandon_network_media(first.message_id, 0)
        .unwrap();
    assert_eq!(
        rig.connector
            .discard_unuploaded_attachment(info.attachment_id)
            .unwrap(),
        DiscardOutcome::KeptUploaded
    );
    assert!(
        rig.connector
            .attachment_remote_object_id(info.attachment_id)
            .unwrap()
            .is_some(),
        "the remote id survives"
    );
    assert!(
        rig.connector
            .native_cipher_file(info.attachment_id)
            .unwrap()
            .exists(),
        "the ciphertext survives"
    );
}

#[test]
fn a_referenced_attachment_is_kept_by_the_unuploaded_discard() {
    let rig = retention_rig();
    let bytes = b"\xff\xd8 referenced";
    let first = pending_attachment_message(&rig.conversation, "m1", 0, bytes);
    rig.connector
        .capture_network_message(first.clone())
        .unwrap();
    let attachment = publish_available(&rig.connector, first.message_id, 0, bytes);
    assert_eq!(
        rig.connector
            .discard_unuploaded_attachment(attachment)
            .unwrap(),
        DiscardOutcome::KeptReferenced
    );
    assert_eq!(
        rig.connector.attachment_info(attachment).unwrap().state,
        AttachmentState::Uploaded
    );
}

#[test]
fn an_unuploaded_unreferenced_attachment_is_discarded_once() {
    let rig = retention_rig();
    let info = rig
        .connector
        .prepare_attachment_from_bytes(b"\xff\xd8 plain", "image/jpeg", "photo.jpg")
        .unwrap();
    assert_eq!(
        rig.connector
            .discard_unuploaded_attachment(info.attachment_id)
            .unwrap(),
        DiscardOutcome::Discarded
    );
    assert!(matches!(
        rig.connector.attachment_info(info.attachment_id),
        Err(Error::NotFound)
    ));
    assert_eq!(
        rig.connector
            .discard_unuploaded_attachment(info.attachment_id)
            .unwrap(),
        DiscardOutcome::AlreadyGone,
        "a retry after success is a no-op"
    );
}

#[test]
fn an_unknown_attachment_is_already_gone() {
    let rig = retention_rig();
    assert_eq!(
        rig.connector
            .discard_unuploaded_attachment(AttachmentId::new())
            .unwrap(),
        DiscardOutcome::AlreadyGone
    );
}

// CORE-FIX-13: an interrupted discard (intent committed, file removal failed) resumes to completion.

fn cleanup_intents(path: &std::path::Path, attachment: AttachmentId) -> i64 {
    raw(path)
        .query_row(
            "SELECT COUNT(*) FROM attachment_cleanup_intents WHERE attachment_id=?",
            [attachment.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn an_interrupted_discard_resumes_once_the_obstruction_clears() {
    use std::os::unix::fs::PermissionsExt;
    let rig = retention_rig();
    let info = rig
        .connector
        .prepare_attachment_from_bytes(b"\xff\xd8 interrupted", "image/jpeg", "photo.jpg")
        .unwrap();
    let cipher = rig
        .connector
        .native_cipher_file(info.attachment_id)
        .unwrap();
    let cipher_dir = cipher.parent().unwrap().to_path_buf();
    let writable = std::fs::metadata(&cipher_dir).unwrap().permissions();
    // Obstruct the file removal while the ciphertext stays: its directory refuses unlinks.
    std::fs::set_permissions(&cipher_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let blocked = rig
        .connector
        .discard_unuploaded_attachment(info.attachment_id);
    std::fs::set_permissions(&cipher_dir, writable).unwrap();
    assert!(blocked.is_err(), "a failed file removal is reported");
    assert!(cipher.exists(), "the ciphertext is still there");
    assert_eq!(
        cleanup_intents(&rig.connector_cfg.database_path, info.attachment_id),
        1,
        "the intent was committed before the removal failed"
    );

    assert_eq!(
        rig.connector
            .discard_unuploaded_attachment(info.attachment_id)
            .unwrap(),
        DiscardOutcome::Discarded,
        "the retry completes the interrupted discard"
    );
    assert!(!cipher.exists(), "the file is gone");
    assert!(matches!(
        rig.connector.attachment_info(info.attachment_id),
        Err(Error::NotFound)
    ));
    assert_eq!(
        cleanup_intents(&rig.connector_cfg.database_path, info.attachment_id),
        0,
        "the intent is gone"
    );
}

#[test]
fn a_cleanup_intent_on_an_uploaded_attachment_keeps_it() {
    let rig = retention_rig();
    let info = rig
        .connector
        .prepare_attachment_from_bytes(b"\xff\xd8 uploaded intent", "image/jpeg", "photo.jpg")
        .unwrap();
    rig.connector
        .mark_attachment_uploaded(info.attachment_id, &Uuid::new_v4().to_string())
        .unwrap();
    raw(&rig.connector_cfg.database_path)
        .execute(
            "INSERT INTO attachment_cleanup_intents(attachment_id) VALUES(?)",
            [info.attachment_id.to_string()],
        )
        .unwrap();
    assert_eq!(
        rig.connector
            .discard_unuploaded_attachment(info.attachment_id)
            .unwrap(),
        DiscardOutcome::KeptUploaded
    );
    assert!(
        rig.connector
            .native_cipher_file(info.attachment_id)
            .unwrap()
            .exists()
    );
    assert!(
        rig.connector
            .attachment_remote_object_id(info.attachment_id)
            .unwrap()
            .is_some()
    );
}
