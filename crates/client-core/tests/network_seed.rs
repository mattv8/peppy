//! Test seeding of network records through the normal apply path, and the pin and folder state
//! read for carrier and network conversation ids.
mod common;

use common::*;
use peppy_client_core::NetworkSeed;
use peppy_client_core::networks::payload::NetworkMessageUpdate;
use peppy_client_core::networks::payload::{
    NetworkAccountStatus, NetworkAttachment, NetworkAttachmentState, NetworkConversation,
    NetworkConversationKind, NetworkDirection, NetworkMessage, NetworkPlaceholder, NetworkReaction,
    NetworkReactions, network_conversation_id, network_message_id,
};
use peppy_domain::{CommandId, MessageId};
use tempfile::TempDir;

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
    direction: NetworkDirection,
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
        direction,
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

fn reader(dir: &TempDir, vault: &Vault) -> Client {
    unlocked(&config(dir, "reader", vault), vault)
}

#[test]
fn seeded_network_records_are_visible_through_the_public_read_apis() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = reader(&dir, &vault);
    let connector = DeviceId::new();
    let mut seed = NetworkSeed::register(&client, connector, vec!["whatsapp".into()]).unwrap();

    let conv = conversation("acct", "chat", "Alice", 20);
    seed.conversation(conv.clone()).unwrap();

    let mut inbound = message(&conv, "m1", NetworkDirection::Incoming, "photo", 30);
    inbound.attachments = vec![NetworkAttachment {
        slot: 0,
        attachment: None,
        media_type: "image/jpeg".into(),
        name: "photo.jpg".into(),
        byte_size: 1024,
        state: NetworkAttachmentState::Available,
    }];
    seed.message(inbound.clone()).unwrap();

    let mut reply = message(&conv, "m2", NetworkDirection::Outgoing, "reply", 40);
    reply.sender_ref = "me".into();
    reply.sender_name = None;
    reply.reply_to_remote_id = Some("m1".into());
    reply.placeholder = NetworkPlaceholder::Disappearing;
    reply.body = String::new();
    seed.message(reply.clone()).unwrap();

    seed.reactions(NetworkReactions {
        message_id: inbound.message_id,
        reactions: vec![NetworkReaction {
            sender_ref: "bob".into(),
            sender_name: None,
            emoji: "👍".into(),
        }],
        observed_at_ms: 35,
    })
    .unwrap();

    let conversations = client.network_conversations().unwrap();
    assert_eq!(conversations.len(), 1);
    assert_eq!(conversations[0].title, "Alice");
    assert_eq!(
        conversations[0].unread_count, 1,
        "only the incoming message is unread"
    );

    let page = client
        .network_messages_page(conv.conversation_id, None, 10)
        .unwrap();
    let remote_ids: Vec<_> = page.iter().map(|row| row.remote_id.as_str()).collect();
    assert_eq!(remote_ids, ["m2", "m1"], "newest first");
    assert_eq!(page[1].attachments.len(), 1);
    assert_eq!(page[1].attachments[0].name, "photo.jpg");
    assert_eq!(page[1].reactions.len(), 1);
    assert_eq!(page[1].reactions[0].emoji, "👍");
    assert_eq!(page[0].direction, NetworkDirection::Outgoing);
    assert_eq!(page[0].reply_to_remote_id.as_deref(), Some("m1"));
    assert_eq!(page[0].placeholder, NetworkPlaceholder::Disappearing);
}

#[test]
fn records_before_a_registration_are_quarantined_and_stay_invisible() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = reader(&dir, &vault);
    let connector = DeviceId::new();
    let conv = conversation("acct", "chat", "Alice", 20);
    let mut unregistered = NetworkSeed::as_device(&client, connector);
    unregistered.conversation(conv.clone()).unwrap_err();
    assert!(client.network_conversations().unwrap().is_empty());

    let mut seed = NetworkSeed::register(&client, connector, vec!["whatsapp".into()]).unwrap();
    seed.conversation(conv.clone()).unwrap();
    assert_eq!(client.network_conversations().unwrap().len(), 1);
}

#[test]
fn pin_state_reads_carrier_conversations() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "carrier", &vault), &vault);
    let conversation = client
        .capture_incoming(incoming("hello", "pin-state-1"))
        .unwrap()
        .conversation_id;
    assert_eq!(
        client.conversation_pin_state(conversation).unwrap(),
        (false, ConversationFolder::Inbox)
    );
    client.set_conversation_pinned(conversation, true).unwrap();
    assert_eq!(
        client.conversation_pin_state(conversation).unwrap(),
        (true, ConversationFolder::Inbox)
    );
    client
        .set_conversation_folder(conversation, ConversationFolder::Archived)
        .unwrap();
    assert_eq!(
        client.conversation_pin_state(conversation).unwrap(),
        (true, ConversationFolder::Archived)
    );
}

#[test]
fn pin_state_reads_network_conversations_and_unknown_ids_default() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = reader(&dir, &vault);
    let connector = DeviceId::new();
    let mut seed = NetworkSeed::register(&client, connector, vec!["whatsapp".into()]).unwrap();
    let conv = conversation("acct", "chat", "Alice", 20);
    seed.conversation(conv.clone()).unwrap();
    seed.message(message(&conv, "m1", NetworkDirection::Incoming, "hi", 30))
        .unwrap();
    assert_eq!(
        client.conversation_pin_state(conv.conversation_id).unwrap(),
        (false, ConversationFolder::Inbox)
    );
    seed.pin(conv.conversation_id, true, 1).unwrap();
    seed.folder(conv.conversation_id, ConversationFolder::Spam, 1)
        .unwrap();
    assert_eq!(
        client.conversation_pin_state(conv.conversation_id).unwrap(),
        (true, ConversationFolder::Spam)
    );
    assert_eq!(
        client
            .conversation_pin_state(ConversationId::new())
            .unwrap(),
        (false, ConversationFolder::Inbox)
    );
}

#[test]
fn seeded_connected_account_is_visible_and_allows_a_network_send() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = reader(&dir, &vault);
    let connector = DeviceId::new();
    let mut seed = NetworkSeed::register(&client, connector, vec!["whatsapp".into()]).unwrap();
    seed.account_state("whatsapp", "acct", NetworkAccountStatus::Connected, "Me")
        .unwrap();
    let account = client.network_account("whatsapp", "acct").unwrap().unwrap();
    assert_eq!(account.state, NetworkAccountStatus::Connected);
    assert_eq!(account.display_name, "Me");

    let conv = conversation("acct", "chat", "Alice", 20);
    seed.conversation(conv.clone()).unwrap();
    client
        .queue_network_send(&conv.conversation_id.to_string(), "hello", None)
        .unwrap();

    seed.account_state("whatsapp", "acct", NetworkAccountStatus::LoggedOut, "Me")
        .unwrap();
    assert!(
        client
            .queue_network_send(&conv.conversation_id.to_string(), "again", None)
            .is_err(),
        "a logged-out account refuses sends"
    );
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn pin_and_folder_setters_accept_a_seeded_network_conversation() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = reader(&dir, &vault);
    let mut seed =
        NetworkSeed::register(&client, DeviceId::new(), vec!["whatsapp".into()]).unwrap();
    let conv = conversation("acct", "chat", "Alice", 20);
    seed.conversation(conv.clone()).unwrap();
    seed.message(message(&conv, "m1", NetworkDirection::Incoming, "hi", 30))
        .unwrap();
    let id = conv.conversation_id;

    client.set_conversation_pinned(id, true).unwrap();
    assert_eq!(
        client.conversation_pin_state(id).unwrap(),
        (true, ConversationFolder::Inbox)
    );
    client.set_conversation_pinned(id, false).unwrap();
    assert_eq!(
        client.conversation_pin_state(id).unwrap(),
        (false, ConversationFolder::Inbox)
    );
    client
        .set_conversation_folder(id, ConversationFolder::Archived)
        .unwrap();
    assert_eq!(
        client.conversation_pin_state(id).unwrap(),
        (false, ConversationFolder::Archived)
    );
    client
        .set_conversation_folder(id, ConversationFolder::Spam)
        .unwrap();
    assert_eq!(
        client.conversation_pin_state(id).unwrap(),
        (false, ConversationFolder::Spam)
    );
    assert!(
        client
            .set_conversation_pinned(ConversationId::new(), true)
            .is_err(),
        "an id known to neither store is still refused"
    );
}

#[test]
fn unread_uses_the_message_id_tiebreaker_of_the_watermark() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = reader(&dir, &vault);
    let mut seed =
        NetworkSeed::register(&client, DeviceId::new(), vec!["whatsapp".into()]).unwrap();
    let conv = conversation("acct", "chat", "Alice", 20);
    seed.conversation(conv.clone()).unwrap();
    let first = message(&conv, "m1", NetworkDirection::Incoming, "one", 30);
    let second = message(&conv, "m2", NetworkDirection::Incoming, "two", 30);
    seed.message(first.clone()).unwrap();
    seed.message(second.clone()).unwrap();
    let (small, big) = if first.message_id.to_string() < second.message_id.to_string() {
        (first.message_id, second.message_id)
    } else {
        (second.message_id, first.message_id)
    };
    assert!(
        client
            .set_network_read_watermark(conv.conversation_id, small)
            .unwrap()
    );
    let conversations = client.network_conversations().unwrap();
    assert_eq!(
        conversations[0].unread_count, 1,
        "the equal-time message with the greater id is unread; {big} is after the watermark"
    );
}

#[test]
fn a_banner_for_a_message_deleted_after_queueing_shows_no_text() {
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

    let conv = conversation("acct", "chat", "Alice", now_ms());
    let inbound = message(
        &conv,
        "m1",
        NetworkDirection::Incoming,
        "secret text",
        now_ms(),
    );
    connector
        .capture_network_conversation(conv.clone())
        .unwrap();
    connector.capture_network_message(inbound.clone()).unwrap();
    server.upload(&connector);
    server.sync(&peer);
    let queued = peer.pending_banner_candidates(10).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].body, "secret text");

    connector
        .capture_network_message_update(NetworkMessageUpdate {
            message_id: inbound.message_id,
            body: None,
            deleted: true,
            attachments: Vec::new(),
            updated_at_ms: now_ms(),
        })
        .unwrap();
    server.upload(&connector);
    server.sync(&peer);
    let after = peer.pending_banner_candidates(10).unwrap();
    assert!(
        after
            .iter()
            .all(|candidate| !candidate.body.contains("secret text")),
        "a deleted message's text is never shown: {after:?}"
    );
}

fn raw_db(path: &std::path::Path) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(path).unwrap();
    let key: String = DB_KEY.iter().map(|byte| format!("{byte:02x}")).collect();
    connection
        .execute_batch(&format!(
            "PRAGMA key = \"x'{key}'\"; PRAGMA cipher_compatibility = 4;"
        ))
        .unwrap();
    connection
}

#[test]
fn carrier_activity_is_the_list_order_key_and_skips_confirmed_cancellations() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "carrier-activity", &vault);
    let client = unlocked(&cfg, &vault);
    let older = client.capture_incoming(incoming("one", "act-1")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3));
    let newer = client.capture_incoming(incoming("two", "act-2")).unwrap();
    let conversation = older.conversation_id;
    assert_eq!(newer.conversation_id, conversation);
    let db = raw_db(&cfg.database_path);
    let sort_of = |message: MessageId| -> i64 {
        db.query_row(
            "SELECT sort_at_ms FROM messages WHERE id=?",
            [message.to_string()],
            |row| row.get(0),
        )
        .unwrap()
    };
    let activity = client.conversation_activity_ms(&[conversation]).unwrap();
    assert_eq!(
        activity.get(&conversation),
        Some(&sort_of(newer.message_id))
    );

    db.execute(
        "INSERT INTO send_cancellations(message_id,command_id,target_gateway_id,state) VALUES(?,?,?,?)",
        [
            newer.message_id.to_string(),
            CommandId::new().to_string(),
            cfg.device_id.to_string(),
            "confirmed".to_string(),
        ],
    )
    .unwrap();
    let activity = client.conversation_activity_ms(&[conversation]).unwrap();
    assert_eq!(
        activity.get(&conversation),
        Some(&sort_of(older.message_id)),
        "a confirmed cancellation no longer counts toward activity"
    );
    assert!(
        client
            .conversation_activity_ms(&[ConversationId::new()])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn network_activity_is_the_newest_sent_time_per_conversation() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = reader(&dir, &vault);
    let mut seed =
        NetworkSeed::register(&client, DeviceId::new(), vec!["whatsapp".into()]).unwrap();
    let conv = conversation("acct", "chat", "Alice", 20);
    let empty = conversation("acct", "quiet", "Bob", 20);
    seed.conversation(conv.clone()).unwrap();
    seed.conversation(empty.clone()).unwrap();
    seed.message(message(&conv, "m1", NetworkDirection::Incoming, "a", 30))
        .unwrap();
    seed.message(message(&conv, "m2", NetworkDirection::Outgoing, "b", 50))
        .unwrap();
    let activity = client
        .conversation_activity_ms(&[conv.conversation_id, empty.conversation_id])
        .unwrap();
    assert_eq!(activity.get(&conv.conversation_id), Some(&50));
    assert!(!activity.contains_key(&empty.conversation_id));
}

#[test]
fn network_conversation_exists_is_a_primary_key_check() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let carrier_cfg = config(&dir, "carrier-exists", &vault);
    let carrier = unlocked(&carrier_cfg, &vault);
    let carrier_conversation = carrier
        .capture_incoming(incoming("hi", "exists-1"))
        .unwrap()
        .conversation_id;
    let client = reader(&dir, &vault);
    let mut seed =
        NetworkSeed::register(&client, DeviceId::new(), vec!["whatsapp".into()]).unwrap();
    let conv = conversation("acct", "chat", "Alice", 20);
    seed.conversation(conv.clone()).unwrap();
    assert!(
        client
            .network_conversation_exists(conv.conversation_id)
            .unwrap()
    );
    assert!(
        !client
            .network_conversation_exists(ConversationId::new())
            .unwrap()
    );
    assert!(
        !client
            .network_conversation_exists(carrier_conversation)
            .unwrap()
    );
}

#[test]
fn conversation_pin_states_batches_carrier_network_and_unknown_ids_in_order() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let carrier = unlocked(&config(&dir, "batch-carrier", &vault), &vault);
    let carrier_conversation = carrier
        .capture_incoming(incoming("hi", "batch-1"))
        .unwrap()
        .conversation_id;
    carrier
        .set_conversation_pinned(carrier_conversation, true)
        .unwrap();
    let client = reader(&dir, &vault);
    let mut seed =
        NetworkSeed::register(&client, DeviceId::new(), vec!["whatsapp".into()]).unwrap();
    let conv = conversation("acct", "chat", "Alice", 20);
    seed.conversation(conv.clone()).unwrap();
    seed.message(message(&conv, "m1", NetworkDirection::Incoming, "hi", 30))
        .unwrap();
    seed.pin(conv.conversation_id, true, 1).unwrap();
    let unknown = ConversationId::new();
    assert_eq!(
        carrier
            .conversation_pin_states(&[carrier_conversation, unknown])
            .unwrap(),
        vec![
            (carrier_conversation, true, ConversationFolder::Inbox),
            (unknown, false, ConversationFolder::Inbox),
        ]
    );
    assert_eq!(
        client
            .conversation_pin_states(&[unknown, conv.conversation_id])
            .unwrap(),
        vec![
            (unknown, false, ConversationFolder::Inbox),
            (conv.conversation_id, true, ConversationFolder::Inbox),
        ]
    );
    assert!(client.conversation_pin_states(&[]).unwrap().is_empty());
    let too_many = vec![unknown; 501];
    assert_invalid_request(client.conversation_pin_states(&too_many));
    assert_invalid_request(client.conversation_activity_ms(&too_many));
}

#[test]
fn network_message_conversation_is_an_indexed_lookup() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = reader(&dir, &vault);
    let mut seed =
        NetworkSeed::register(&client, DeviceId::new(), vec!["whatsapp".into()]).unwrap();
    let conv = conversation("acct", "chat", "Alice", 20);
    seed.conversation(conv.clone()).unwrap();
    let inbound = message(&conv, "m1", NetworkDirection::Incoming, "hi", 30);
    seed.message(inbound.clone()).unwrap();
    assert_eq!(
        client
            .network_message_conversation(inbound.message_id)
            .unwrap(),
        Some(conv.conversation_id)
    );
    assert_eq!(
        client
            .network_message_conversation(MessageId::new())
            .unwrap(),
        None
    );
}

#[test]
fn intended_connector_networks_follow_the_unechoed_registration_and_revocation() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop_cfg = config(&dir, "intent-desktop", &vault);
    let connector_device = DeviceId::new();
    let desktop = unlocked(&desktop_cfg, &vault);
    let mut server = Server::default();

    assert!(
        desktop
            .intended_network_connector_networks(connector_device)
            .unwrap()
            .is_empty()
    );
    desktop
        .register_network_connector(connector_device, vec!["whatsapp".into()], false)
        .unwrap();
    assert_eq!(
        desktop
            .intended_network_connector_networks(connector_device)
            .unwrap(),
        vec!["whatsapp".to_owned()],
        "a queued, not yet echoed registration is the intent right away"
    );

    server.upload(&desktop);
    server.sync(&desktop);
    assert_eq!(
        desktop
            .intended_network_connector_networks(connector_device)
            .unwrap(),
        vec!["whatsapp".to_owned()],
        "after the echo the journaled registration gives the same intent"
    );

    desktop
        .register_network_connector(connector_device, vec!["whatsapp".into()], true)
        .unwrap();
    assert!(
        desktop
            .intended_network_connector_networks(connector_device)
            .unwrap()
            .is_empty(),
        "a queued revocation is the intent right away"
    );
    server.upload(&desktop);
    server.sync(&desktop);
    assert!(
        desktop
            .intended_network_connector_networks(connector_device)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn intent_survives_ack_and_partial_ingest_until_the_journal_applies_the_registration() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop = unlocked(&config(&dir, "fix6-desktop", &vault), &vault);
    let connector_device = DeviceId::new();
    let mut server = Server::default();

    desktop
        .register_network_connector(connector_device, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    assert_eq!(
        desktop
            .intended_network_connector_networks(connector_device)
            .unwrap(),
        vec!["whatsapp".to_owned()],
        "acknowledged by the server but not journaled: still the intent"
    );

    let cursor = server.log.len() as u64;
    let echo = server.log.last().unwrap().clone();
    assert_eq!(
        desktop.ingest(&echo, Cursor(cursor)).unwrap(),
        IngestResult::Journaled
    );
    assert_eq!(
        desktop
            .intended_network_connector_networks(connector_device)
            .unwrap(),
        vec!["whatsapp".to_owned()],
        "journaled but not applied: still the intent"
    );
    desktop.apply_pending(100).unwrap();
    assert_eq!(
        desktop
            .intended_network_connector_networks(connector_device)
            .unwrap(),
        vec!["whatsapp".to_owned()],
        "applied: the journal and the intent agree"
    );
}

#[test]
fn a_revocation_acknowledged_but_not_applied_is_the_intent_over_an_applied_registration() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop = unlocked(&config(&dir, "fix6-revoke", &vault), &vault);
    let connector_device = DeviceId::new();
    let mut server = Server::default();

    desktop
        .register_network_connector(connector_device, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&desktop);
    assert_eq!(
        desktop
            .intended_network_connector_networks(connector_device)
            .unwrap(),
        vec!["whatsapp".to_owned()]
    );

    desktop
        .register_network_connector(connector_device, vec!["whatsapp".into()], true)
        .unwrap();
    server.upload(&desktop);
    assert!(
        desktop
            .intended_network_connector_networks(connector_device)
            .unwrap()
            .is_empty(),
        "an acknowledged revocation, not yet journaled, wins over the applied registration"
    );
    server.sync(&desktop);
    assert!(
        desktop
            .intended_network_connector_networks(connector_device)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_seeded_network_attachment_opens_through_the_native_open_path() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = reader(&dir, &vault);
    let mut seed =
        NetworkSeed::register(&client, DeviceId::new(), vec!["whatsapp".into()]).unwrap();
    let conv = conversation("acct", "chat", "Alice", 20);
    seed.conversation(conv.clone()).unwrap();

    let bytes = b"\xff\xd8network image bytes";
    let attachment = seed
        .available_attachment(&conv, "m1", "image/jpeg", bytes)
        .unwrap();
    assert!(client.network_attachment_exists(attachment).unwrap());
    assert!(
        !client
            .network_attachment_exists(peppy_client_core::AttachmentId::new())
            .unwrap()
    );

    let page = client
        .network_messages_page(conv.conversation_id, None, 10)
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(
        page[0].attachments[0].attachment_id.as_deref(),
        Some(attachment.to_string().as_str())
    );
    let opened = client.open_native_plaintext(attachment).unwrap();
    assert_eq!(std::fs::read(opened.path()).unwrap(), bytes);
}

#[test]
fn latest_message_keys_name_the_greatest_id_among_101_ties_and_keep_deleted_rows() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let cfg = config(&dir, "latest-keys", &vault);
    let client = unlocked(&cfg, &vault);
    let mut seed =
        NetworkSeed::register(&client, DeviceId::new(), vec!["whatsapp".into()]).unwrap();
    let conv = conversation("acct", "chat", "Alice", 20);
    let quiet = conversation("acct", "quiet", "Bob", 20);
    seed.conversation(conv.clone()).unwrap();
    seed.conversation(quiet.clone()).unwrap();

    // 101 messages tied at the newest time. Inserted in descending id order, so the last insert
    // has the smallest id and insertion order disagrees with id order.
    let mut messages: Vec<NetworkMessage> = (0..101)
        .map(|index| {
            message(
                &conv,
                &format!("tie-{index:03}"),
                NetworkDirection::Incoming,
                "x",
                30,
            )
        })
        .collect();
    messages.sort_by_key(|message| std::cmp::Reverse(message.message_id.to_string()));
    let greatest = messages[0].message_id;
    for message in messages.clone() {
        seed.message(message).unwrap();
    }

    let keys = client
        .network_latest_message_keys(&[conv.conversation_id, quiet.conversation_id])
        .unwrap();
    assert_eq!(keys.get(&conv.conversation_id), Some(&(30, greatest)));
    assert!(
        !keys.contains_key(&quiet.conversation_id),
        "a conversation with no stored message is absent"
    );

    // Deleted rows count: the greatest stored row is deleted, and the key still names it.
    raw_db(&cfg.database_path)
        .execute(
            "UPDATE network_messages SET deleted=1 WHERE message_id=?",
            [greatest.to_string()],
        )
        .unwrap();
    let keys = client
        .network_latest_message_keys(&[conv.conversation_id])
        .unwrap();
    assert_eq!(keys.get(&conv.conversation_id), Some(&(30, greatest)));
    assert!(
        client
            .set_network_read_watermark(conv.conversation_id, greatest)
            .unwrap(),
        "the watermark accepts the key it was given"
    );

    let too_many = vec![quiet.conversation_id; 501];
    assert_invalid_request(client.network_latest_message_keys(&too_many));
}

#[test]
fn intent_does_not_decode_settled_history() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let desktop = unlocked(&config(&dir, "fix8-settled", &vault), &vault);
    let connector = DeviceId::new();
    let mut server = Server::default();

    desktop
        .register_network_connector(connector, vec!["whatsapp".into()], false)
        .unwrap();
    server.upload(&desktop);
    server.sync(&desktop);
    for _ in 0..200 {
        desktop
            .register_network_connector(DeviceId::new(), vec!["signal".into()], false)
            .unwrap();
    }
    server.upload(&desktop);
    server.sync(&desktop);
    // `sync` applies at most 100 records, so drain the journal: every echo must be settled.
    while desktop.apply_pending(100).unwrap().applied > 0 {}
    assert_eq!(
        desktop
            .intended_network_connector_networks(connector)
            .unwrap(),
        vec!["whatsapp".to_owned()]
    );

    // Every applied registration's outbox row is settled, so none of those rows may be decoded.
    // Corrupt exactly those. The local setup capability is acknowledged but never journaled, so it
    // stays unsettled and is left intact.
    let cfg_path = dir.path().join("fix8-settled.db");
    raw_db(&cfg_path)
        .execute(
            "UPDATE outbox SET wire=X'00' WHERE state='acknowledged' AND envelope_id IN \
             (SELECT envelope_id FROM journal WHERE status='applied')",
            [],
        )
        .unwrap();
    assert_eq!(
        desktop
            .intended_network_connector_networks(connector)
            .unwrap(),
        vec!["whatsapp".to_owned()],
        "settled rows are excluded in SQL, so their corrupt bytes are never read"
    );

    // A newer, unsettled revocation is still the intent.
    desktop
        .register_network_connector(connector, vec!["whatsapp".into()], true)
        .unwrap();
    assert!(
        desktop
            .intended_network_connector_networks(connector)
            .unwrap()
            .is_empty()
    );
}
