use crate::networks::{ConversationSource, network_source};
use peppy_client_core::{
    LocalSearchHit, LocalSearchPage, Message, MessageWindow, SearchIndexProgress, SearchIndexState,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use ts_rs::TS;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(rename_all = "lowercase")]
pub enum SearchKind {
    All,
    Conversation,
    Message,
    Contact,
}

impl From<SearchKind> for peppy_client_core::SearchKind {
    fn from(value: SearchKind) -> Self {
        match value {
            SearchKind::All => Self::All,
            SearchKind::Conversation => Self::Conversation,
            SearchKind::Message => Self::Message,
            SearchKind::Contact => Self::Contact,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "LocalSearchRequest", rename_all = "camelCase")]
pub struct LocalSearchRequestView {
    pub query: String,
    #[serde(default)]
    #[ts(optional)]
    pub kind: Option<SearchKind>,
    #[serde(default)]
    #[ts(optional)]
    pub cursor: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "AdvanceSearchIndexInput", rename_all = "camelCase")]
pub struct AdvanceSearchIndexInputView {
    #[serde(default)]
    #[ts(optional)]
    pub budget_rows: Option<usize>,
}

impl From<LocalSearchRequestView> for peppy_client_core::LocalSearchRequest {
    fn from(value: LocalSearchRequestView) -> Self {
        Self {
            query: value.query,
            kind: value.kind.map(Into::into),
            cursor: value.cursor,
            limit: value.limit,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[ts(rename = "LocalSearchHit", rename_all = "camelCase")]
pub enum LocalSearchHitView {
    Conversation {
        conversation_id: String,
        title: String,
        subtitle: String,
        /// Present only for a network conversation; carrier hits omit it.
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        source: Option<ConversationSource>,
    },
    Message {
        conversation_id: String,
        message_id: String,
        title: String,
        snippet: String,
        timestamp: String,
        /// Present only for a network conversation; carrier hits omit it.
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        source: Option<ConversationSource>,
    },
    Contact {
        book_id: String,
        contact_id: String,
        title: String,
        subtitle: String,
        phones: Vec<String>,
        phone_count: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        organization: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        book_label: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        avatar_url: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        match_field: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        match_snippet: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "SearchHasMore", rename_all = "camelCase")]
pub struct SearchHasMoreView {
    pub conversation: bool,
    pub message: bool,
    pub contact: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(rename = "SearchIndexState", rename_all = "lowercase")]
pub enum SearchIndexStateView {
    Ready,
    Indexing,
}

impl From<SearchIndexState> for SearchIndexStateView {
    fn from(value: SearchIndexState) -> Self {
        match value {
            SearchIndexState::Ready => Self::Ready,
            SearchIndexState::Indexing => Self::Indexing,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "LocalSearchPage", rename_all = "camelCase")]
pub struct LocalSearchPageView {
    pub query: String,
    pub items: Vec<LocalSearchHitView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub next_cursor: Option<String>,
    pub index_state: SearchIndexStateView,
    pub has_more: SearchHasMoreView,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "SearchIndexProgress", rename_all = "camelCase")]
pub struct SearchIndexProgressView {
    pub index_state: SearchIndexStateView,
    pub processed: usize,
    pub remaining: usize,
}

pub fn local_search_page_view(page: LocalSearchPage) -> LocalSearchPageView {
    let sources: HashMap<String, ConversationSource> = page
        .network_sources
        .iter()
        .map(|source| (source.conversation_id.clone(), network_source(source)))
        .collect();
    LocalSearchPageView {
        query: page.query,
        items: page
            .items
            .into_iter()
            .map(|hit| match hit {
                LocalSearchHit::Conversation {
                    conversation_id,
                    title,
                    subtitle,
                } => LocalSearchHitView::Conversation {
                    source: sources.get(&conversation_id).cloned(),
                    conversation_id,
                    title,
                    subtitle,
                },
                LocalSearchHit::Message {
                    conversation_id,
                    message_id,
                    title,
                    snippet,
                    timestamp,
                } => LocalSearchHitView::Message {
                    source: sources.get(&conversation_id).cloned(),
                    conversation_id,
                    message_id,
                    title,
                    snippet,
                    timestamp,
                },
                LocalSearchHit::Contact {
                    book_id,
                    contact_id,
                    title,
                    subtitle,
                    phones,
                    phone_count,
                    organization,
                    book_label,
                    photo_attachment_id: _,
                    match_field,
                    match_snippet,
                } => LocalSearchHitView::Contact {
                    book_id,
                    contact_id,
                    title,
                    subtitle,
                    phones,
                    phone_count,
                    organization,
                    book_label,
                    avatar_url: None,
                    match_field,
                    match_snippet,
                },
            })
            .collect(),
        next_cursor: page.next_cursor,
        index_state: page.index_state.into(),
        has_more: SearchHasMoreView {
            conversation: page.has_more.conversation,
            message: page.has_more.message,
            contact: page.has_more.contact,
        },
    }
}

pub fn search_index_progress_view(progress: SearchIndexProgress) -> SearchIndexProgressView {
    SearchIndexProgressView {
        index_state: progress.index_state.into(),
        processed: progress.processed,
        remaining: progress.remaining,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, TS)]
#[serde(
    tag = "direction",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
#[ts(rename = "MessageWindowRequest", rename_all = "lowercase")]
pub enum MessageWindowRequestView {
    Around {
        conversation_id: String,
        message_id: String,
    },
    Older {
        conversation_id: String,
        message_id: String,
    },
    Newer {
        conversation_id: String,
        message_id: String,
    },
    Refresh {
        conversation_id: String,
        message_ids: Vec<String>,
    },
}

impl From<MessageWindowRequestView> for peppy_client_core::MessageWindowRequest {
    fn from(value: MessageWindowRequestView) -> Self {
        match value {
            MessageWindowRequestView::Around {
                conversation_id,
                message_id,
            } => Self::Around {
                conversation_id,
                message_id,
            },
            MessageWindowRequestView::Older {
                conversation_id,
                message_id,
            } => Self::Older {
                conversation_id,
                message_id,
            },
            MessageWindowRequestView::Newer {
                conversation_id,
                message_id,
            } => Self::Newer {
                conversation_id,
                message_id,
            },
            MessageWindowRequestView::Refresh {
                conversation_id,
                message_ids,
            } => Self::Refresh {
                conversation_id,
                message_ids,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(rename = "MessageWindow", rename_all = "camelCase")]
pub struct MessageWindowView<T> {
    pub conversation_id: String,
    pub messages: Vec<T>,
    pub has_older: bool,
    pub has_newer: bool,
}

pub fn message_window_view<T>(
    window: MessageWindow,
    mut message_view: impl FnMut(Message) -> T,
) -> MessageWindowView<T> {
    MessageWindowView {
        conversation_id: window.conversation_id,
        messages: window.messages.into_iter().map(&mut message_view).collect(),
        has_older: window.has_older,
        has_newer: window.has_newer,
    }
}

pub fn try_message_window_view<T, E>(
    window: MessageWindow,
    mut message_view: impl FnMut(Message) -> Result<T, E>,
) -> Result<MessageWindowView<T>, E> {
    Ok(MessageWindowView {
        conversation_id: window.conversation_id,
        messages: window
            .messages
            .into_iter()
            .map(&mut message_view)
            .collect::<Result<_, _>>()?,
        has_older: window.has_older,
        has_newer: window.has_newer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message_view;
    use peppy_client_core::{
        ConversationId, DeviceId, Direction, MessageId, MessagePayload, MessageRecord,
        SourceSequence, Transport,
    };
    use serde_json::json;

    #[test]
    fn network_hits_carry_their_source_and_carrier_hits_do_not() {
        use peppy_client_core::{NetworkConversationSource, SearchHasMore};
        let page = LocalSearchPage {
            query: "lamp".into(),
            items: vec![
                LocalSearchHit::Message {
                    conversation_id: "network-conversation".into(),
                    message_id: "network-message".into(),
                    title: "Alice".into(),
                    snippet: "lamp".into(),
                    timestamp: "30".into(),
                },
                LocalSearchHit::Conversation {
                    conversation_id: "network-conversation".into(),
                    title: "Alice".into(),
                    subtitle: String::new(),
                },
                LocalSearchHit::Message {
                    conversation_id: "carrier-conversation".into(),
                    message_id: "carrier-message".into(),
                    title: "Message".into(),
                    snippet: "lamp".into(),
                    timestamp: "40".into(),
                },
            ],
            next_cursor: None,
            index_state: SearchIndexState::Ready,
            has_more: SearchHasMore {
                conversation: false,
                message: false,
                contact: false,
            },
            network_sources: vec![NetworkConversationSource {
                conversation_id: "network-conversation".into(),
                network: "whatsapp".into(),
                account_id: "acct".into(),
                account_state: None,
                account_label: None,
            }],
        };
        let view = serde_json::to_value(local_search_page_view(page)).unwrap();
        let expected = json!({"kind": "network", "network": "whatsapp", "accountId": "acct", "label": "WhatsApp"});
        assert_eq!(view["items"][0]["source"], expected);
        assert_eq!(view["items"][1]["source"], expected);
        assert!(view["items"][2].get("source").is_none());
    }

    #[test]
    fn contact_search_projection_omits_private_attachment_and_missing_fields() {
        let page = LocalSearchPage {
            query: "ada".into(),
            network_sources: Vec::new(),
            items: vec![LocalSearchHit::Contact {
                book_id: "book".into(),
                contact_id: "contact".into(),
                title: "Ada".into(),
                subtitle: String::new(),
                phones: vec!["123".into()],
                phone_count: 1,
                organization: None,
                book_label: None,
                photo_attachment_id: Some("private-attachment".into()),
                match_field: None,
                match_snippet: None,
            }],
            next_cursor: None,
            index_state: SearchIndexState::Ready,
            has_more: peppy_client_core::SearchHasMore {
                conversation: false,
                message: false,
                contact: false,
            },
        };
        let value = serde_json::to_value(local_search_page_view(page)).unwrap();
        assert_eq!(
            value["items"][0],
            json!({
                "kind": "contact", "bookId": "book", "contactId": "contact",
                "title": "Ada", "subtitle": "", "phones": ["123"], "phoneCount": 1
            })
        );
        assert!(!value.to_string().contains("private-attachment"));
    }

    #[test]
    fn contact_search_projection_preserves_display_metadata() {
        let page = LocalSearchPage {
            query: "ada".into(),
            network_sources: Vec::new(),
            items: vec![LocalSearchHit::Contact {
                book_id: "book".into(),
                contact_id: "contact".into(),
                title: "Ada".into(),
                subtitle: String::new(),
                phones: vec!["123".into(), "456".into()],
                phone_count: 4,
                organization: Some("Org".into()),
                book_label: Some("Phone".into()),
                photo_attachment_id: None,
                match_field: Some("Email".into()),
                match_snippet: Some("ada@example.com".into()),
            }],
            next_cursor: None,
            index_state: SearchIndexState::Ready,
            has_more: peppy_client_core::SearchHasMore {
                conversation: false,
                message: false,
                contact: false,
            },
        };
        let value = serde_json::to_value(local_search_page_view(page)).unwrap();
        assert_eq!(
            value["items"][0],
            json!({
                "kind": "contact", "bookId": "book", "contactId": "contact",
                "title": "Ada", "subtitle": "", "phones": ["123", "456"], "phoneCount": 4,
                "organization": "Org", "bookLabel": "Phone", "matchField": "Email",
                "matchSnippet": "ada@example.com"
            })
        );
    }

    #[test]
    fn local_search_hit_variants_serialize_camel_case_identifiers() {
        let cases = [
            (
                LocalSearchHitView::Conversation {
                    conversation_id: "conversation".into(),
                    title: "Conversation".into(),
                    subtitle: "Subtitle".into(),
                    source: None,
                },
                json!({"kind":"conversation","conversationId":"conversation","title":"Conversation","subtitle":"Subtitle"}),
            ),
            (
                LocalSearchHitView::Message {
                    conversation_id: "conversation".into(),
                    message_id: "message".into(),
                    title: "Message".into(),
                    snippet: "Snippet".into(),
                    timestamp: "1".into(),
                    source: None,
                },
                json!({"kind":"message","conversationId":"conversation","messageId":"message","title":"Message","snippet":"Snippet","timestamp":"1"}),
            ),
            (
                LocalSearchHitView::Contact {
                    book_id: "book".into(),
                    contact_id: "contact".into(),
                    title: "Contact".into(),
                    subtitle: "Subtitle".into(),
                    phones: vec![],
                    phone_count: 0,
                    organization: None,
                    book_label: None,
                    avatar_url: None,
                    match_field: None,
                    match_snippet: None,
                },
                json!({"kind":"contact","bookId":"book","contactId":"contact","title":"Contact","subtitle":"Subtitle","phones":[],"phoneCount":0}),
            ),
        ];

        for (hit, expected) in cases {
            assert_eq!(serde_json::to_value(hit).unwrap(), expected);
        }
    }

    #[test]
    fn request_dtos_deserialize_wire_casing_and_convert_to_core() {
        let request: LocalSearchRequestView = serde_json::from_value(json!({
            "query": "alice",
            "kind": "message",
            "cursor": "opaque",
            "limit": 6,
        }))
        .unwrap();
        let core_request: peppy_client_core::LocalSearchRequest = request.into();
        assert_eq!(
            core_request.kind,
            Some(peppy_client_core::SearchKind::Message)
        );
        assert_eq!(core_request.limit, Some(6));

        let request: MessageWindowRequestView = serde_json::from_value(json!({
            "direction": "refresh",
            "conversationId": "conversation",
            "messageIds": ["message"],
        }))
        .unwrap();
        assert!(matches!(
            peppy_client_core::MessageWindowRequest::from(request),
            peppy_client_core::MessageWindowRequest::Refresh { conversation_id, message_ids }
                if conversation_id == "conversation" && message_ids == ["message"]
        ));
    }

    #[test]
    fn message_window_mapper_accepts_the_existing_message_view() {
        let message = Message {
            payload: MessagePayload {
                reply_to: None,
                record: MessageRecord {
                    message_id: MessageId::new(),
                    conversation_id: ConversationId::new(),
                    source_sequence: SourceSequence(1),
                    attachments: vec![],
                },
                source_device_id: DeviceId::new(),
                provider_message_id: None,
                sender_address: None,
                recipients: vec![],
                subject: None,
                body: "Hello".into(),
                transport: Transport::Sms,
                direction: Direction::Outgoing,
                rcs_capture: false,
                imported: false,
                sent_at_ms: Some(2),
                ordered_at_ms: None,
                mms_context: None,
            },
            seen: true,
            send_state: None,
            status_at_ms: None,
            send_refusal: None,
            target_gateway_id: None,
            send_cancel_requested: false,
            sent_again_message_id: None,
            sent_again_conversation_id: None,
            send_route: None,
            reactions: Vec::new(),
            own_reaction_request: None,
            reactable: None,
        };
        let source = MessageWindow {
            conversation_id: message.payload.record.conversation_id.to_string(),
            messages: vec![message.clone(), message.clone(), message],
            network_messages: Vec::new(),
            has_older: true,
            has_newer: false,
        };
        let fallible = try_message_window_view(source.clone(), |message| {
            Ok::<_, &'static str>(message_view(&message, vec![]))
        })
        .unwrap();
        let mut calls = 0;
        let rejected = try_message_window_view(source.clone(), |message| {
            calls += 1;
            if calls == 2 {
                Err("projection-failed")
            } else {
                Ok(message_view(&message, vec![]))
            }
        });
        assert_eq!(rejected.err(), Some("projection-failed"));
        assert_eq!(calls, 2);
        let window = message_window_view(source, |message| message_view(&message, vec![]));
        assert_eq!(
            serde_json::to_value(fallible).unwrap(),
            serde_json::to_value(&window).unwrap()
        );

        let value = serde_json::to_value(window).unwrap();
        assert_eq!(value["messages"][0]["body"], "Hello");
        assert!(value["messages"][0].get("id").is_some());
        assert_eq!(value["hasOlder"], true);
        assert_eq!(value["hasNewer"], false);
    }
}
