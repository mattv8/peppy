//! Desktop views of network conversations and messages (spec §5.2, ADR §9 and A9).
//!
//! Network views never carry carrier transport. A message names its network through `network`,
//! and a conversation names it through `source`, which is absent for carrier conversations.

use crate::group::{GroupState, GroupView};
use crate::reactions::{MessageReactionView, ReactionActorView};
use crate::search::MessageWindowView;
use crate::{
    AttachmentStateDto, AttachmentView, ConversationView, MessageReplyView, MessageSender,
    MessageStatus, MessageView,
};
use peppy_client_core::networks::apply::StoredAttachment;
use peppy_client_core::networks::payload::{
    NetworkAccountStatus, NetworkAttachmentState, NetworkConversationKind, NetworkDirection,
    NetworkParticipant, NetworkPlaceholder, NetworkReaction,
};
use peppy_client_core::networks::store::{
    NetworkAccountView, NetworkConversationView, NetworkMessageView, NetworkReplyTarget,
};
use peppy_client_core::{
    Client, ConversationFolder, ConversationId, Error, MessageId, MessageWindowRequest,
    NetworkConversationSource,
};
use serde::Serialize;
use std::collections::{HashMap, hash_map::Entry};

/// Longest conversation preview and reply excerpt, in characters.
const PREVIEW_CHARS: usize = 160;
const EXCERPT_CHARS: usize = 120;

/// The network a conversation belongs to. Serialized as `{kind:"network", network, accountId, label}`,
/// plus `accountState` and `accountLabel` when the connector has reported the account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
#[ts(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum ConversationSource {
    Network {
        network: String,
        account_id: String,
        label: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        account_state: Option<NetworkAccountStateView>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        account_label: Option<String>,
    },
}

/// Connector account state. Serialized as the snake_case wire value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum NetworkAccountStateView {
    Connected,
    Connecting,
    LoggedOut,
    BadCredentials,
    Paused,
}

impl From<NetworkAccountStatus> for NetworkAccountStateView {
    fn from(value: NetworkAccountStatus) -> Self {
        match value {
            NetworkAccountStatus::Connected => Self::Connected,
            NetworkAccountStatus::Connecting => Self::Connecting,
            NetworkAccountStatus::LoggedOut => Self::LoggedOut,
            NetworkAccountStatus::BadCredentials => Self::BadCredentials,
            NetworkAccountStatus::Paused => Self::Paused,
        }
    }
}

/// Why a network message has no content. The body stays empty for these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPlaceholderView {
    Disappearing,
    ViewOnce,
    Unsupported,
}

/// The placeholder view of a stored placeholder; `None` for ordinary content.
pub fn network_placeholder_view(placeholder: NetworkPlaceholder) -> Option<NetworkPlaceholderView> {
    match placeholder {
        NetworkPlaceholder::None => None,
        NetworkPlaceholder::Disappearing => Some(NetworkPlaceholderView::Disappearing),
        NetworkPlaceholder::ViewOnce => Some(NetworkPlaceholderView::ViewOnce),
        NetworkPlaceholder::Unsupported => Some(NetworkPlaceholderView::Unsupported),
    }
}

/// The label a network shows in lists, headers and route badges. Networks have no logo (trademark
/// rule); the label is the plain name.
pub fn network_label(network: &str) -> String {
    match network {
        "whatsapp" => "WhatsApp".into(),
        other => {
            let mut chars = other.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

/// The desktop source of a search hit's network conversation.
pub fn network_source(source: &NetworkConversationSource) -> ConversationSource {
    ConversationSource::Network {
        network: source.network.clone(),
        account_id: source.account_id.clone(),
        label: network_label(&source.network),
        account_state: source.account_state.map(NetworkAccountStateView::from),
        account_label: source.account_label.clone(),
    }
}

fn excerpt(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// Display names, or the remote reference when a participant has no name.
fn participant_names(participants: &[NetworkParticipant]) -> Vec<String> {
    participants
        .iter()
        .map(|participant| {
            participant
                .name
                .clone()
                .unwrap_or_else(|| participant.reference.clone())
        })
        .collect()
}

/// Reactions grouped by emoji in first-seen order. Actors are other people, never the user.
fn grouped_reactions(reactions: &[NetworkReaction]) -> Option<Vec<MessageReactionView>> {
    let mut grouped: Vec<MessageReactionView> = Vec::new();
    for reaction in reactions {
        let actor = ReactionActorView {
            is_self: false,
            address: Some(reaction.sender_ref.clone()),
        };
        match grouped
            .iter_mut()
            .find(|existing| existing.emoji == reaction.emoji)
        {
            Some(existing) => existing.actors.push(actor),
            None => grouped.push(MessageReactionView {
                emoji: reaction.emoji.clone(),
                actors: vec![actor],
            }),
        }
    }
    (!grouped.is_empty()).then_some(grouped)
}

/// The reply summary of a network target. An unloaded target has no sender and no excerpt.
pub fn network_reply_view(target: &NetworkReplyTarget) -> MessageReplyView {
    let outgoing = target.direction == Some(NetworkDirection::Outgoing);
    MessageReplyView {
        message_id: target.message_id.to_string(),
        sender: if outgoing {
            MessageSender::SelfSent
        } else {
            MessageSender::Other
        },
        sender_address: if outgoing {
            None
        } else {
            target.sender_ref.clone()
        },
        sender_name: if outgoing {
            None
        } else {
            target.sender_name.clone()
        },
        excerpt: target
            .body
            .as_deref()
            .map(|body| excerpt(body, EXCERPT_CHARS)),
        available: target.available,
    }
}

/// A network conversation list row. `account` is the connector's record of the conversation's
/// account, when one is known. Messages are loaded separately through `network_message_page`.
pub fn network_conversation_view(view: &NetworkConversationView) -> ConversationView {
    network_conversation_view_with_account(view, None)
}

/// `network_conversation_view` with the connector's account record, which fills `accountState`
/// and `accountLabel` on the source.
pub fn network_conversation_view_with_account(
    view: &NetworkConversationView,
    account: Option<&NetworkAccountView>,
) -> ConversationView {
    let names = participant_names(&view.participants);
    let group = (view.kind == NetworkConversationKind::Group).then(|| GroupView {
        name: (!view.title.is_empty()).then(|| view.title.clone()),
        members: names.clone(),
        state: GroupState::Live,
        member_revision: "0".into(),
        can_create: false,
        create_needs_confirmation: false,
        can_change_members: false,
        member_changes: Vec::new(),
        member_change_settling: false,
        can_change_name: false,
        name_change_unavailable_reason: None,
        name_change: None,
        notices: Vec::new(),
    });
    ConversationView {
        id: view.conversation_id.to_string(),
        name: view.title.clone(),
        nickname: None,
        preview: view
            .preview
            .as_deref()
            .map(|preview| excerpt(preview, PREVIEW_CHARS))
            .unwrap_or_default(),
        unread: view.unread_count,
        messages: Vec::new(),
        has_older_messages: None,
        participants: (!names.is_empty()).then_some(names),
        recipientless_draft: false,
        draft_only: false,
        compose_intent: false,
        pinned: false,
        folder: ConversationFolder::Inbox,
        folder_reason: None,
        unblock: None,
        can_unblock: false,
        rcs_encryption: None,
        rcs_history_gap: false,
        group,
        reaction_support: None,
        reaction_gateway_id: None,
        source: Some(network_source(&NetworkConversationSource {
            conversation_id: view.conversation_id.to_string(),
            network: view.network.clone(),
            account_id: view.account_id.clone(),
            account_state: account.map(|account| account.state),
            account_label: account
                .map(|account| account.display_name.clone())
                .filter(|name| !name.is_empty()),
        })),
    }
}

/// A projected network message, with its outgoing send state mapped to the UI status (ADR A9).
pub fn network_message_view(view: &NetworkMessageView) -> MessageView {
    let (sender, status) = match view.direction {
        NetworkDirection::Incoming => (MessageSender::Other, None),
        NetworkDirection::Outgoing => (
            MessageSender::SelfSent,
            Some(outgoing_status(view.send_state.as_deref())),
        ),
    };
    MessageView {
        id: view.message_id.to_string(),
        revision: format!("{}:{}:{}", view.local_order, view.edited, view.deleted),
        sender,
        sender_address: Some(view.sender_ref.clone()),
        sender_name: view.sender_name.clone().filter(|name| !name.is_empty()),
        body: view.body.clone(),
        one_time_code: None,
        timestamp: view.sent_at_ms.to_string(),
        ordered_at: None,
        status,
        status_at: None,
        time_fallback: None,
        group_hint: None,
        attachments: view
            .attachments
            .iter()
            .map(|attachment| attachment_view(view.message_id, attachment))
            .collect(),
        transport: None,
        subject: None,
        participants: None,
        rcs_reported: false,
        send_cancellation: None,
        send_recovery: None,
        sent_again: None,
        reactions: grouped_reactions(&view.reactions),
        own_reaction_request: None,
        reactable: None,
        reply_to: None,
        network: Some(view.network.clone()),
        network_placeholder: network_placeholder_view(view.placeholder),
    }
}

/// The UI status of an outgoing message from its send request (ADR A9). A message without a
/// request was sent from the phone's own app, so it reads as sent.
fn outgoing_status(send_state: Option<&str>) -> MessageStatus {
    match send_state {
        None | Some("sent") => MessageStatus::Sent,
        Some("sending") => MessageStatus::QueuedLocal,
        Some("failed") => MessageStatus::FailedConfirmed,
        Some("not_sent") => MessageStatus::FailedBeforeSubmit,
        Some(_) => MessageStatus::Unknown,
    }
}

/// Ready, pending, or failed with a short code. Descriptors are never exposed to the view.
fn attachment_view(message_id: MessageId, attachment: &StoredAttachment) -> AttachmentView {
    let (state, error) = match attachment.state {
        NetworkAttachmentState::Available => (AttachmentStateDto::Ready, None),
        NetworkAttachmentState::Pending => (AttachmentStateDto::Pending, None),
        NetworkAttachmentState::TooLarge => (AttachmentStateDto::Failed, Some("too_large")),
        NetworkAttachmentState::QuotaFull => (AttachmentStateDto::Failed, Some("quota_full")),
        NetworkAttachmentState::Failed => (AttachmentStateDto::Failed, Some("failed")),
        NetworkAttachmentState::Expired => (AttachmentStateDto::Failed, Some("expired")),
    };
    AttachmentView {
        id: attachment
            .attachment_id
            .clone()
            .unwrap_or_else(|| format!("{message_id}:{}", attachment.slot)),
        name: attachment.name.clone(),
        media_type: attachment.media_type.clone(),
        byte_size: attachment.byte_size,
        state,
        error: error.map(str::to_owned),
        preview_url: None,
        transfer: None,
        retryable: None,
        media_hold: None,
        media_meta: None,
        remote_state: None,
        local_available: None,
        draft_state: None,
        index: None,
        rcs_state: None,
        rcs_send_status: None,
    }
}

/// Network conversations, newest first, as list rows.
pub fn network_conversations(client: &Client) -> Result<Vec<ConversationView>, Error> {
    let rows = client.network_conversations()?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let accounts: HashMap<(String, String), NetworkAccountView> = client
        .network_accounts()?
        .into_iter()
        .map(|account| {
            (
                (account.network.clone(), account.account_id.clone()),
                account,
            )
        })
        .collect();
    Ok(rows
        .iter()
        .map(|row| {
            let account = accounts.get(&(row.network.clone(), row.account_id.clone()));
            network_conversation_view_with_account(row, account)
        })
        .collect())
}

/// Looks up one network conversation as a list row, with its connector account state when available.
/// Work is independent of other conversations, but counts the selected thread's unread rows.
pub fn network_conversation(
    client: &Client,
    conversation_id: ConversationId,
) -> Result<Option<ConversationView>, Error> {
    let Some(row) = client.network_conversation(conversation_id)? else {
        return Ok(None);
    };
    let account = client.network_account(&row.network, &row.account_id)?;
    Ok(Some(network_conversation_view_with_account(
        &row,
        account.as_ref(),
    )))
}

/// One page of a network conversation, newest first. `before` is the `(sent_at_ms, local_order)`
/// of the last message of the previous page.
pub fn network_message_page(
    client: &Client,
    conversation_id: &str,
    before: Option<(i64, i64)>,
    limit: u32,
) -> Result<Vec<MessageView>, Error> {
    let conversation: ConversationId = conversation_id
        .parse()
        .map_err(|_| Error::InvalidRequest("conversation id"))?;
    let rows = client.network_messages_page(conversation, before, limit)?;
    message_views(client, &rows)
}

/// Message views with each reply's target summary attached. A target that several replies
/// quote is read once per page.
fn message_views(client: &Client, rows: &[NetworkMessageView]) -> Result<Vec<MessageView>, Error> {
    let mut targets: HashMap<(ConversationId, &str), NetworkReplyTarget> = HashMap::new();
    let mut views = Vec::with_capacity(rows.len());
    for row in rows {
        let mut view = network_message_view(row);
        if let Some(remote_id) = row.reply_to_remote_id.as_deref() {
            let target = match targets.entry((row.conversation_id, remote_id)) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let target = client.network_reply_target(row.conversation_id, remote_id)?;
                    entry.insert(target)
                }
            };
            view.reply_to = Some(network_reply_view(target));
        }
        views.push(view);
    }
    Ok(views)
}

/// A message window of a network conversation. Carrier conversations come back empty; the
/// desktop reads those through the carrier window.
pub fn network_message_window(
    client: &Client,
    request: MessageWindowRequest,
) -> Result<MessageWindowView<MessageView>, Error> {
    let window = client.load_message_window(request)?;
    Ok(MessageWindowView {
        conversation_id: window.conversation_id,
        messages: message_views(client, &window.network_messages)?,
        has_older: window.has_older,
        has_newer: window.has_newer,
    })
}

/// Queues a text (and optional reply) send from a network conversation. Returns the request id.
/// The connector makes one attempt; the composer shows the outcome from the send state.
pub fn queue_network_send(
    client: &Client,
    conversation_id: &str,
    body: &str,
    reply_to_message_id: Option<&str>,
) -> Result<String, Error> {
    client.queue_network_send(conversation_id, body, reply_to_message_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_client_core::networks::payload::{NetworkAccountStatus, NetworkPlaceholder};
    use peppy_client_core::networks::store::NetworkAccountView;
    use serde_json::json;

    fn conversation() -> NetworkConversationView {
        NetworkConversationView {
            conversation_id: "7a8b0c1d-2e3f-8a4b-9c5d-6e7f8a9b0c1d".parse().unwrap(),
            network: "whatsapp".into(),
            account_id: "acct-1".into(),
            remote_ref: "chat-1".into(),
            kind: peppy_client_core::networks::payload::NetworkConversationKind::Direct,
            title: "Alice".into(),
            participants: Vec::new(),
            ephemeral_timer_s: None,
            updated_at_ms: 20,
            unread_count: 3,
            preview: None,
        }
    }

    fn message(direction: NetworkDirection, send_state: Option<&str>) -> NetworkMessageView {
        NetworkMessageView {
            message_id: "11111111-2222-8333-8444-555555555555"
                .parse::<MessageId>()
                .unwrap(),
            local_order: 9,
            conversation_id: conversation().conversation_id,
            network: "whatsapp".into(),
            account_id: "acct-1".into(),
            remote_id: "r1".into(),
            request_id: None,
            direction,
            sender_ref: "alice".into(),
            sender_name: Some("Alice".into()),
            body: "hello".into(),
            reply_to_remote_id: None,
            sent_at_ms: 30,
            attachments: Vec::new(),
            placeholder: peppy_client_core::networks::payload::NetworkPlaceholder::None,
            imported: false,
            deleted: false,
            edited: false,
            send_state: send_state.map(str::to_owned),
            send_refusal: None,
            reactions: Vec::new(),
        }
    }

    #[test]
    fn an_account_state_and_label_come_with_the_conversation_source() {
        let account = NetworkAccountView {
            network: "whatsapp".into(),
            account_id: "acct-1".into(),
            state: NetworkAccountStatus::Connected,
            display_name: "Alice's phone".into(),
        };
        let row = network_conversation_view_with_account(&conversation(), Some(&account));
        let json = serde_json::to_value(&row).unwrap();
        assert_eq!(
            json["source"],
            json!({
                "kind": "network",
                "network": "whatsapp",
                "accountId": "acct-1",
                "label": "WhatsApp",
                "accountState": "connected",
                "accountLabel": "Alice's phone"
            })
        );
    }

    #[test]
    fn a_source_without_an_account_row_omits_the_account_fields() {
        let row = network_conversation_view_with_account(&conversation(), None);
        let json = serde_json::to_value(&row).unwrap();
        assert!(json["source"].get("accountState").is_none());
        assert!(json["source"].get("accountLabel").is_none());
    }

    #[test]
    fn placeholders_map_to_views_and_leave_the_body_empty() {
        let cases = [
            (NetworkPlaceholder::None, None),
            (
                NetworkPlaceholder::Disappearing,
                Some(NetworkPlaceholderView::Disappearing),
            ),
            (
                NetworkPlaceholder::ViewOnce,
                Some(NetworkPlaceholderView::ViewOnce),
            ),
            (
                NetworkPlaceholder::Unsupported,
                Some(NetworkPlaceholderView::Unsupported),
            ),
        ];
        for (placeholder, expected) in cases {
            let mut stored = message(NetworkDirection::Incoming, None);
            stored.placeholder = placeholder;
            stored.body = String::new();
            let view = network_message_view(&stored);
            assert_eq!(view.network_placeholder, expected, "{placeholder:?}");
            assert!(view.body.is_empty());
        }
    }

    #[test]
    fn labels_name_networks_in_plain_words() {
        assert_eq!(network_label("whatsapp"), "WhatsApp");
        assert_eq!(network_label("slack"), "Slack");
        assert_eq!(network_label(""), "");
    }

    #[test]
    fn a_network_conversation_carries_its_source_and_a_carrier_one_has_none() {
        let view = network_conversation_view_with_account(&conversation(), None);
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(
            json["source"],
            json!({"kind": "network", "network": "whatsapp", "accountId": "acct-1", "label": "WhatsApp"})
        );
        assert_eq!(json["unread"], json!(3));
        assert_eq!(json["name"], json!("Alice"));
        assert_eq!(json["folder"], json!("inbox"));
        let carrier = serde_json::to_value(ConversationView {
            source: None,
            ..view
        })
        .unwrap();
        assert!(carrier.get("source").is_none());
    }

    #[test]
    fn outgoing_send_states_map_to_the_ui_status() {
        let cases = [
            (Some("sending"), Some(MessageStatus::QueuedLocal)),
            (Some("sent"), Some(MessageStatus::Sent)),
            (Some("failed"), Some(MessageStatus::FailedConfirmed)),
            (Some("not_sent"), Some(MessageStatus::FailedBeforeSubmit)),
            (Some("unknown"), Some(MessageStatus::Unknown)),
            (None, Some(MessageStatus::Sent)),
        ];
        for (state, expected) in cases {
            let view = network_message_view(&message(NetworkDirection::Outgoing, state));
            assert_eq!(view.sender, MessageSender::SelfSent);
            assert_eq!(view.status, expected, "send state {state:?}");
        }
    }

    #[test]
    fn incoming_messages_have_no_status_and_name_their_network_not_a_carrier() {
        let view = network_message_view(&message(NetworkDirection::Incoming, None));
        assert_eq!(view.sender, MessageSender::Other);
        assert_eq!(view.status, None);
        assert_eq!(view.sender_address.as_deref(), Some("alice"));
        assert_eq!(view.network.as_deref(), Some("whatsapp"));
        assert_eq!(view.transport, None);
        assert_eq!(view.timestamp, "30");
        let json = serde_json::to_value(&view).unwrap();
        assert!(json.get("transport").is_none());
        assert_eq!(json["network"], json!("whatsapp"));
    }

    #[test]
    fn group_rows_carry_members_a_preview_and_a_live_group() {
        let mut group = conversation();
        group.kind = NetworkConversationKind::Group;
        group.participants = vec![
            NetworkParticipant {
                reference: "bob@s".into(),
                name: Some("Bob".into()),
            },
            NetworkParticipant {
                reference: "carol@s".into(),
                name: None,
            },
        ];
        group.preview = Some("see you".into());
        let row = network_conversation_view_with_account(&group, None);
        assert_eq!(row.preview, "see you");
        assert_eq!(
            row.participants,
            Some(vec!["Bob".to_owned(), "carol@s".to_owned()])
        );
        let view = row.group.expect("group view");
        assert_eq!(view.name.as_deref(), Some("Alice"));
        assert_eq!(view.members, vec!["Bob".to_owned(), "carol@s".to_owned()]);
        assert_eq!(view.state, GroupState::Live);
    }

    #[test]
    fn direct_rows_have_no_group_and_no_participant_list_when_none_are_known() {
        let row = network_conversation_view_with_account(&conversation(), None);
        assert!(row.group.is_none());
        assert!(row.participants.is_none());
        assert!(row.preview.is_empty());
    }

    #[test]
    fn reactions_group_by_emoji_with_unowned_actors() {
        let reaction = |sender: &str, emoji: &str| NetworkReaction {
            sender_ref: sender.into(),
            sender_name: None,
            emoji: emoji.into(),
        };
        let mut view = message(NetworkDirection::Incoming, None);
        view.reactions = vec![
            reaction("bob", "👍"),
            reaction("carol", "👍"),
            reaction("bob", "😂"),
        ];
        let reactions = network_message_view(&view).reactions.expect("reactions");
        assert_eq!(reactions.len(), 2);
        assert_eq!(reactions[0].emoji, "👍");
        let addresses: Vec<_> = reactions[0]
            .actors
            .iter()
            .map(|actor| (actor.is_self, actor.address.clone()))
            .collect();
        assert_eq!(
            addresses,
            vec![
                (false, Some("bob".to_owned())),
                (false, Some("carol".to_owned()))
            ]
        );
        assert_eq!(reactions[1].emoji, "😂");
        assert!(
            network_message_view(&message(NetworkDirection::Incoming, None))
                .reactions
                .is_none()
        );
    }

    #[test]
    fn a_network_message_carries_its_sender_name_and_omits_it_when_unknown() {
        let named = network_message_view(&message(NetworkDirection::Incoming, None));
        assert_eq!(named.sender_name.as_deref(), Some("Alice"));
        assert_eq!(named.sender_address.as_deref(), Some("alice"));
        assert_eq!(
            serde_json::to_value(&named).unwrap()["senderName"],
            json!("Alice")
        );
        let mut unnamed = message(NetworkDirection::Incoming, None);
        unnamed.sender_name = Some(String::new());
        let view = network_message_view(&unnamed);
        assert!(view.sender_name.is_none());
        assert!(
            serde_json::to_value(&view)
                .unwrap()
                .get("senderName")
                .is_none()
        );
    }

    #[test]
    fn reply_targets_map_to_reply_views_and_unloaded_targets_say_so() {
        let id: MessageId = "11111111-2222-8333-8444-555555555555".parse().unwrap();
        let loaded = network_reply_view(&NetworkReplyTarget {
            message_id: id,
            available: true,
            direction: Some(NetworkDirection::Incoming),
            sender_ref: Some("alice".into()),
            sender_name: Some("Alice".into()),
            body: Some("hello".into()),
        });
        assert_eq!(loaded.message_id, id.to_string());
        assert_eq!(loaded.sender, MessageSender::Other);
        assert_eq!(loaded.sender_address.as_deref(), Some("alice"));
        assert_eq!(loaded.sender_name.as_deref(), Some("Alice"));
        assert_eq!(loaded.excerpt.as_deref(), Some("hello"));
        assert!(loaded.available);
        let outgoing = network_reply_view(&NetworkReplyTarget {
            message_id: id,
            available: true,
            direction: Some(NetworkDirection::Outgoing),
            sender_ref: None,
            sender_name: Some("Me".into()),
            body: Some("mine".into()),
        });
        assert_eq!(outgoing.sender, MessageSender::SelfSent);
        assert!(outgoing.sender_name.is_none());
        let unloaded = network_reply_view(&NetworkReplyTarget {
            message_id: id,
            available: false,
            direction: None,
            sender_ref: None,
            sender_name: None,
            body: None,
        });
        assert!(!unloaded.available);
        assert_eq!(unloaded.sender, MessageSender::Other);
        assert!(unloaded.sender_address.is_none());
        assert!(unloaded.sender_name.is_none());
        assert!(unloaded.excerpt.is_none());
    }

    #[test]
    fn attachment_states_map_to_ready_pending_or_failed_with_a_code() {
        let stored = |state| StoredAttachment {
            slot: 0,
            attachment_id: None,
            media_type: "image/png".into(),
            name: "a.png".into(),
            byte_size: 4,
            state,
        };
        let mut view = message(NetworkDirection::Incoming, None);
        view.attachments = vec![
            stored(NetworkAttachmentState::Available),
            stored(NetworkAttachmentState::Pending),
            stored(NetworkAttachmentState::QuotaFull),
        ];
        let rendered = network_message_view(&view).attachments;
        assert_eq!(rendered[0].state, AttachmentStateDto::Ready);
        assert_eq!(rendered[0].id, "11111111-2222-8333-8444-555555555555:0");
        assert_eq!(rendered[1].state, AttachmentStateDto::Pending);
        assert_eq!(rendered[2].state, AttachmentStateDto::Failed);
        assert_eq!(rendered[2].error.as_deref(), Some("quota_full"));
        assert_eq!(rendered[2].retryable, None);
    }

    #[test]
    fn network_conversations_projects_account_state_and_label() {
        let directory = tempfile::TempDir::new().unwrap();
        let db_path = directory.path().join("networks-batch.db");
        let client = Client::open(
            peppy_client_core::ClientConfig {
                database_path: db_path.clone(),
                vault_id: peppy_client_core::VaultId::new(),
                device_id: peppy_client_core::DeviceId::new(),
            },
            peppy_client_core::DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap();
        {
            let db = rusqlite::Connection::open(&db_path).unwrap();
            db.execute_batch(
                "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
            )
            .unwrap();
            db.execute(
                "INSERT INTO network_accounts(network,account_id,producer_device_id,display_name,state,observed_at_ms,producer_sequence,authorized_by_cursor) VALUES('whatsapp','acct-1','dev-1','Primary WA','connected',10,1,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO network_conversations(conversation_id,network,account_id,producer_device_id,remote_ref,kind,title,participants_json,ephemeral_timer_s,updated_at_ms,producer_sequence,authorized_by_cursor) VALUES('7a8b0c1d-2e3f-8a4b-9c5d-6e7f8a9b0c1d','whatsapp','acct-1','dev-1','chat-1','direct','Alice','[]',NULL,20,1,1),('7a8b0c1d-2e3f-8a4b-9c5d-6e7f8a9b0c1e','whatsapp','acct-2','dev-1','chat-2','direct','Bob','[]',NULL,10,2,1)",
                [],
            )
            .unwrap();
        }
        assert_eq!(client.network_accounts().unwrap().len(), 1);
        let rows = network_conversations(&client).unwrap();
        assert_eq!(rows.len(), 2);
        let first = serde_json::to_value(&rows[0]).unwrap();
        assert_eq!(first["source"]["accountState"], "connected");
        assert_eq!(first["source"]["accountLabel"], "Primary WA");
        let second = serde_json::to_value(&rows[1]).unwrap();
        assert!(second["source"].get("accountState").is_none());
        assert!(second["source"].get("accountLabel").is_none());

        let conv_a: ConversationId = "7a8b0c1d-2e3f-8a4b-9c5d-6e7f8a9b0c1d".parse().unwrap();
        let conv_b: ConversationId = "7a8b0c1d-2e3f-8a4b-9c5d-6e7f8a9b0c1e".parse().unwrap();
        let single_a = network_conversation(&client, conv_a)
            .unwrap()
            .expect("conv_a must exist");
        let single_b = network_conversation(&client, conv_b)
            .unwrap()
            .expect("conv_b must exist");
        assert_eq!(serde_json::to_value(&single_a).unwrap(), first);
        assert_eq!(serde_json::to_value(&single_b).unwrap(), second);
        assert!(
            network_conversation(&client, ConversationId::new())
                .unwrap()
                .is_none()
        );
    }
}
