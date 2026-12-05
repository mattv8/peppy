//! Plugin read APIs: one SQL-paged page of conversation summaries in list order, and one indexed
//! query that answers whether an attachment belongs to any message.
mod common;

use common::*;
use std::{fs, path::Path};
use tempfile::TempDir;

/// Captures one incoming text per conversation, each from its own sender, so every message opens a
/// new conversation. Returns the conversation IDs in creation order.
fn conversations(client: &Client, count: usize) -> Vec<ConversationId> {
    (0..count)
        .map(|index| {
            let mut message = incoming(&format!("hello {index}"), &format!("page-{index}"));
            message.sender_address = format!("+1555{index:07}");
            client.capture_incoming(message).unwrap().conversation_id
        })
        .collect()
}

/// Receives one MMS whose only part is a prepared attachment. Returns the conversation and the
/// attachment ID; the attachment is part of a message.
fn receive_media(
    client: &Client,
    source: &Path,
    sender: &str,
    name: &str,
) -> (ConversationId, AttachmentId) {
    let attachment_id = client
        .prepare_attachment(source, "image/png", name)
        .unwrap()
        .attachment_id;
    let acquisition = client
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: format!("any-message-{sender}"),
                subscription_id: "sim-1".into(),
                provider_message_id: name.into(),
                provider_thread_id: None,
            },
            direction: Direction::Incoming,
            sender_address: Some(sender.into()),
            recipients: vec![],
            subject: None,
            body: String::new(),
            imported: false,
            observed_at_ms: 1_700_000_000_000,
            provider_read: None,
            transaction_id: None,
        })
        .unwrap();
    client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "image", attachment_id)
        .unwrap();
    let conversation = client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap()
        .conversation_id;
    (conversation, attachment_id)
}

#[test]
fn a_page_is_the_matching_slice_of_the_list_order_with_the_total() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "pages", &vault), &vault);
    conversations(&client, 40);
    let listed: Vec<_> = client
        .list_conversations()
        .unwrap()
        .into_iter()
        .map(|row| (row.conversation_id, row.unread_count))
        .collect();
    assert_eq!(listed.len(), 40);

    for (offset, limit) in [(0, 10), (10, 10), (35, 10), (40, 10), (0, 1), (3, 100)] {
        let page = client.conversation_page(offset, limit).unwrap();
        assert_eq!(page.total, 40, "offset {offset} limit {limit}");
        let expected = &listed[offset.min(40)..(offset + limit).min(40)];
        let actual: Vec<_> = page
            .items
            .iter()
            .map(|item| (item.conversation_id, item.unread_count))
            .collect();
        assert_eq!(actual, expected, "offset {offset} limit {limit}");
    }
    assert!(matches!(
        client.conversation_page(0, 0),
        Err(Error::InvalidRequest(_))
    ));
}

#[test]
fn any_message_membership_is_one_check_for_message_media_only() {
    let dir = TempDir::new().unwrap();
    let vault = Vault::new();
    let client = unlocked(&config(&dir, "membership", &vault), &vault);
    let source = dir.path().join("image.bin");
    fs::write(&source, b"plugin read fixture").unwrap();

    let (first_conversation, first) = receive_media(&client, &source, "+15551110001", "first.png");
    let (second_conversation, second) =
        receive_media(&client, &source, "+15551110002", "second.png");
    let orphan = client
        .prepare_attachment(&source, "image/png", "orphan.png")
        .unwrap()
        .attachment_id;
    let unknown = AttachmentId::new();

    assert!(client.attachment_belongs_to_any_message(first).unwrap());
    assert!(client.attachment_belongs_to_any_message(second).unwrap());
    assert!(!client.attachment_belongs_to_any_message(orphan).unwrap());
    assert!(!client.attachment_belongs_to_any_message(unknown).unwrap());

    // The per-conversation check still scopes each attachment to its own conversation.
    assert!(
        client
            .attachment_belongs_to_conversation(first_conversation, first)
            .unwrap()
    );
    assert!(
        !client
            .attachment_belongs_to_conversation(second_conversation, first)
            .unwrap()
    );
}
