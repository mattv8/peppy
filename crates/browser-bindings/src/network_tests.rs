//! Network conversations in the browser core: read-only views with `source`, routed history and
//! message windows, and a send refused before the carrier path (spec §5.2, ADR A9 and A10).

use super::*;
use peppy_client_core::networks::payload::{
    NetworkConversation, NetworkConversationKind, NetworkDirection, NetworkMessage,
    NetworkPlaceholder, network_conversation_id, network_message_id,
};
use peppy_client_core::{IncomingSms, NetworkSeed};
use peppy_crypto::{create_vault_check_header, derive_root_key};

const NETWORK_READ_ONLY: &str = "Network conversations are read-only in the browser.";

struct Fixture {
    _root: tempfile::TempDir,
    core: BrowserCore,
    network: ConversationId,
    carrier: ConversationId,
    older: MessageId,
    newer: MessageId,
}

fn reply(response: &str) -> Value {
    serde_json::from_str(response).unwrap()
}

fn value(response: &str) -> Value {
    let response = reply(response);
    assert_eq!(response["ok"], true, "{response}");
    response["value"].clone()
}

fn dispatch(core: &mut BrowserCore, command: Value) -> Value {
    reply(&core.dispatch(&command.to_string()))
}

fn conversation_named<'a>(snapshot: &'a Value, id: &str) -> &'a Value {
    snapshot["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap_or_else(|| panic!("no conversation {id} in {snapshot}"))
}

fn bodies(messages: &Value) -> Vec<String> {
    messages
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["body"].as_str().unwrap().to_owned())
        .collect()
}

fn network_message(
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

/// An unlocked browser core with one carrier conversation and one WhatsApp conversation holding
/// two messages (`older` at 10 ms, `newer` at 20 ms), journaled through the normal apply path.
fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let vault = VaultId::new();
    let device = DeviceId::new();
    let connector = DeviceId::new();
    let key = [7u8; 32];
    let mut core = BrowserCore::new(root.path().to_path_buf());
    value(&core.dispatch(
        &json!({"command":"open","args":{"vaultId":vault.to_string(),"deviceId":device.to_string(),"databaseKey":key,"origin":"https://peppy.test/","deviceRole":"device"}})
            .to_string(),
    ));
    let profile = KeyProfile::new(vault.0, 1).unwrap();
    let header = create_vault_check_header(
        &derive_root_key("passphrase", &profile).unwrap(),
        profile.clone(),
    )
    .unwrap();
    value(&core.dispatch(
        &json!({"command":"unlock","args":{"profile":profile.clone(),"header":header.clone(),"passphrase":"passphrase"}})
            .to_string(),
    ));
    let client = core.client().unwrap();
    let carrier = client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15551230001".into(),
            body: "carrier body".into(),
            provider_message_id: Some("carrier-1".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    let conversation = NetworkConversation {
        conversation_id: network_conversation_id("whatsapp", "acct-1", "chat-1"),
        network: "whatsapp".into(),
        account_id: "acct-1".into(),
        remote_ref: "chat-1".into(),
        kind: NetworkConversationKind::Direct,
        title: "Alice".into(),
        participants: Vec::new(),
        ephemeral_timer_s: None,
        updated_at_ms: 20,
    };
    let older = network_message(&conversation, "m1", "older body", 10);
    let newer = network_message(&conversation, "m2", "newer body", 20);
    {
        let mut seed = NetworkSeed::register(client, connector, vec!["whatsapp".into()]).unwrap();
        seed.conversation(conversation.clone()).unwrap();
        seed.message(older.clone()).unwrap();
        seed.message(newer.clone()).unwrap();
    }
    Fixture {
        _root: root,
        core,
        network: conversation.conversation_id,
        carrier,
        older: older.message_id,
        newer: newer.message_id,
    }
}

#[test]
fn network_conversation_ids_are_recognised_and_nothing_else_is() {
    let fx = fixture();
    let client = fx.core.client().unwrap();
    assert!(is_network_conversation(client, &fx.network.to_string()).unwrap());
    assert!(!is_network_conversation(client, &fx.carrier.to_string()).unwrap());
    assert!(!is_network_conversation(client, "not-an-id").unwrap());
    assert!(!is_network_conversation(client, &ConversationId::new().to_string()).unwrap());
}

#[test]
fn carrier_seen_batch_rejects_missing_id_without_partial_read() {
    let mut fx = fixture();
    let client = fx.core.client().unwrap();
    let carrier = client.unread_message_batches().unwrap()[0][0];
    let outbox = client.pending_outbox_count().unwrap();
    let result = dispatch(
        &mut fx.core,
        json!({"command":"mark_seen","args":{"visibleMessageIds":[carrier.to_string(), MessageId::new().to_string()]}}),
    );
    assert_eq!(result["ok"], false);
    assert_eq!(result["error"]["code"], "not-found");
    assert_eq!(
        fx.core.client().unwrap().unread_count(fx.carrier).unwrap(),
        1
    );
    assert_eq!(
        fx.core.client().unwrap().pending_outbox_count().unwrap(),
        outbox
    );
    let result = dispatch(
        &mut fx.core,
        json!({"command":"mark_seen","args":{"visibleMessageIds":[]}}),
    );
    assert_eq!(result["ok"], true, "{result}");
    let result = dispatch(
        &mut fx.core,
        json!({"command":"mark_seen","args":{"visibleMessageIds":vec![carrier.to_string(); peppy_client_core::MAX_SEEN_BATCH_SIZE + 1]}}),
    );
    assert_eq!(result["ok"], false, "{result}");
    assert_eq!(
        fx.core.client().unwrap().unread_count(fx.carrier).unwrap(),
        1
    );
    let result = dispatch(
        &mut fx.core,
        json!({"command":"mark_seen","args":{"visibleMessageIds":vec![carrier.to_string(); peppy_client_core::MAX_SEEN_BATCH_SIZE]}}),
    );
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(
        fx.core.client().unwrap().unread_count(fx.carrier).unwrap(),
        0
    );
    assert!(fx.core.client().unwrap().pending_outbox_count().unwrap() > outbox);
}

#[test]
fn network_seen_and_mark_all_use_watermarks_without_mutating_mixed_batches() {
    let mut fx = fixture();
    let batches = dispatch(
        &mut fx.core,
        json!({"command":"unread_message_batches","args":{}}),
    );
    let batches = batches["value"].as_array().unwrap();
    let carrier = batches[0][0].as_str().unwrap().to_owned();
    assert!(
        batches
            .iter()
            .any(|batch| batch == &json!([fx.newer.to_string()]))
    );
    let mixed = dispatch(
        &mut fx.core,
        json!({"command":"mark_seen","args":{"visibleMessageIds":[carrier, fx.newer.to_string()]}}),
    );
    assert_eq!(mixed["ok"], false);
    assert_eq!(
        fx.core.client().unwrap().unread_count(fx.carrier).unwrap(),
        1
    );
    let seen = dispatch(
        &mut fx.core,
        json!({"command":"mark_seen","args":{"visibleMessageIds":[fx.newer.to_string(),fx.older.to_string()]}}),
    );
    assert_eq!(seen["ok"], true, "{seen}");
    let network = fx.core.client().unwrap().network_conversations().unwrap();
    assert_eq!(
        network
            .iter()
            .find(|row| row.conversation_id == fx.network)
            .unwrap()
            .unread_count,
        0
    );
    let result = dispatch(
        &mut fx.core,
        json!({"command":"mark_read_batch","args":{"messageIds":[fx.newer.to_string()]}}),
    );
    assert_eq!(result["value"], "0");
}

#[test]
fn mark_all_excludes_archived_and_spam_networks() {
    for folder in [
        peppy_client_core::ConversationFolder::Archived,
        peppy_client_core::ConversationFolder::Spam,
    ] {
        let mut fx = fixture();
        fx.core
            .client()
            .unwrap()
            .set_conversation_folder(fx.network, folder)
            .unwrap();
        let batches = dispatch(
            &mut fx.core,
            json!({"command":"unread_message_batches","args":{}}),
        );
        let batches = batches["value"].as_array().unwrap().clone();
        assert!(
            !batches
                .iter()
                .any(|batch| batch == &json!([fx.newer.to_string()]))
        );
        for batch in batches {
            let result = dispatch(
                &mut fx.core,
                json!({"command":"mark_read_batch","args":{"messageIds":batch}}),
            );
            assert_eq!(result["ok"], true, "{result}");
        }
        assert_eq!(
            fx.core.client().unwrap().unread_count(fx.carrier).unwrap(),
            0
        );
        let network = fx.core.client().unwrap().network_conversations().unwrap();
        assert_eq!(
            network
                .iter()
                .find(|row| row.conversation_id == fx.network)
                .unwrap()
                .unread_count,
            2
        );
    }
}

#[test]
fn network_batches_reject_other_threads_and_advance_only_once() {
    let mut fx = fixture();
    let conversation = NetworkConversation {
        conversation_id: network_conversation_id("whatsapp", "acct-1", "chat-2"),
        network: "whatsapp".into(),
        account_id: "acct-1".into(),
        remote_ref: "chat-2".into(),
        kind: NetworkConversationKind::Direct,
        title: "Bob".into(),
        participants: Vec::new(),
        ephemeral_timer_s: None,
        updated_at_ms: 20,
    };
    let other = network_message(&conversation, "m3", "other", 20);
    let tied = network_message(&conversation, "m4", "tied", 20);
    {
        let mut seed = NetworkSeed::register(
            fx.core.client().unwrap(),
            DeviceId::new(),
            vec!["whatsapp".into()],
        )
        .unwrap();
        seed.conversation(conversation).unwrap();
        seed.message(other.clone()).unwrap();
        seed.message(tied.clone()).unwrap();
    }
    for command in ["mark_seen", "mark_read_batch"] {
        let args = if command == "mark_seen" {
            json!({"visibleMessageIds":[fx.newer.to_string(), other.message_id.to_string()]})
        } else {
            json!({"messageIds":[fx.newer.to_string(), other.message_id.to_string()]})
        };
        let result = dispatch(&mut fx.core, json!({"command":command,"args":args}));
        assert_eq!(result["ok"], false, "{result}");
    }
    let result = dispatch(
        &mut fx.core,
        json!({"command":"mark_read_batch","args":{"messageIds":[fx.newer.to_string()]}}),
    );
    assert_eq!(result["value"], "1");
    let result = dispatch(
        &mut fx.core,
        json!({"command":"mark_read_batch","args":{"messageIds":[fx.older.to_string()]}}),
    );
    assert_eq!(result["value"], "0");
    let rows = fx.core.client().unwrap().network_conversations().unwrap();
    assert_eq!(
        rows.iter()
            .find(|row| row.conversation_id == other.conversation_id)
            .unwrap()
            .unread_count,
        2
    );
    let result = dispatch(
        &mut fx.core,
        json!({"command":"mark_seen","args":{"visibleMessageIds":[other.message_id.to_string(), tied.message_id.to_string()]}}),
    );
    assert_eq!(result["ok"], true, "{result}");
    let rows = fx.core.client().unwrap().network_conversations().unwrap();
    assert_eq!(
        rows.iter()
            .find(|row| row.conversation_id == other.conversation_id)
            .unwrap()
            .unread_count,
        0
    );
}

#[test]
fn snapshot_lists_network_conversations_with_their_source_and_loads_only_the_active_one() {
    let mut fx = fixture();
    let network = fx.network.to_string();
    let carrier = fx.carrier.to_string();
    let list = value(
        &fx.core
            .dispatch(&json!({"command":"snapshot","args":{}}).to_string()),
    );
    let net = conversation_named(&list, &network);
    assert_eq!(
        net["source"],
        json!({"kind":"network","network":"whatsapp","accountId":"acct-1","label":"WhatsApp"})
    );
    assert_eq!(
        net["messages"],
        json!([]),
        "inactive network rows carry no messages"
    );
    assert!(conversation_named(&list, &carrier).get("source").is_none());

    let active = value(
        &fx.core
            .dispatch(&json!({"command":"snapshot","args":{"conversationId":network}}).to_string()),
    );
    let net = conversation_named(&active, &network);
    assert_eq!(bodies(&net["messages"]), vec!["newer body", "older body"]);
    assert_eq!(net["messages"][0]["network"], "whatsapp");
    assert_eq!(net["hasOlderMessages"], false);
    assert!(net["messages"][0].get("source").is_none());

    let metadata = value(
        &fx.core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":network,"metadataOnly":true}})
                .to_string(),
        ),
    );
    assert_eq!(
        conversation_named(&metadata, &network)["messages"],
        json!([])
    );
}

#[test]
fn load_history_pages_network_messages_older_than_the_anchor() {
    let mut fx = fixture();
    let page = value(&fx.core.dispatch(
        &json!({"command":"load_history","args":{"conversationId":fx.network.to_string(),"beforeMessageId":fx.newer.to_string()}})
            .to_string(),
    ));
    assert_eq!(page["conversationId"], fx.network.to_string());
    assert_eq!(bodies(&page["messages"]), vec!["older body"]);
    assert_eq!(page["hasMore"], false);
}

#[test]
fn load_message_window_returns_network_messages_around_an_anchor() {
    let mut fx = fixture();
    let window = value(&fx.core.dispatch(
        &json!({"command":"load_message_window","args":{"direction":"around","conversationId":fx.network.to_string(),"messageId":fx.older.to_string()}})
            .to_string(),
    ));
    assert_eq!(window["conversationId"], fx.network.to_string());
    let found = bodies(&window["messages"]);
    assert!(found.contains(&"older body".to_owned()), "{window}");
    assert!(found.iter().all(|body| body.ends_with("body")), "{window}");
}

#[test]
fn send_draft_to_a_network_conversation_is_refused_before_the_carrier_path() {
    let mut fx = fixture();
    let response = dispatch(
        &mut fx.core,
        json!({"command":"send_draft","args":{"id":"draft-net","conversationId":fx.network.to_string(),"text":"hello","recipientIds":[],"attachmentIds":[],"gatewayId":"gw","simId":"sim","expectedRevision":"1"}}),
    );
    assert_eq!(response["ok"], false, "{response}");
    assert_eq!(response["error"]["code"], "network-read-only");
    assert_eq!(response["error"]["message"], NETWORK_READ_ONLY);
}

#[test]
fn send_draft_to_a_carrier_conversation_is_not_refused_as_network() {
    let mut fx = fixture();
    let response = dispatch(
        &mut fx.core,
        json!({"command":"send_draft","args":{"id":"draft-carrier","conversationId":fx.carrier.to_string(),"text":"hello","recipientIds":["+15551230001"],"attachmentIds":[],"gatewayId":"gw","simId":"sim","expectedRevision":"1"}}),
    );
    assert_ne!(response["error"]["code"], "network-read-only", "{response}");
}
