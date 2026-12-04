//! Read-only vault data for host methods. The session-backed implementation calls only existing
//! read-only `Session` methods; anything the session cannot yet provide returns `unavailable`.
use super::dto::{self, host_error, AttachmentSource, MessageSource};
use super::permissions::MediaScope;
use crate::dto::{AttachmentStateDto, MessageSender};
use crate::session::Session;
use peppy_client_core::ConversationId;
use peppy_plugin_api::{
    ContactsSearchResult, ConversationsListResult, HostError, HostErrorCode, MessagesPageResult,
    PluginMedia,
};
use std::str::FromStr;
use std::sync::Arc;

pub trait PluginDataSource: Send + Sync {
    fn conversations(
        &self,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<ConversationsListResult, HostError>;

    /// Messages are returned oldest first; `before` pages toward older messages.
    fn messages_page(
        &self,
        conversation_id: &str,
        before: Option<&str>,
        limit: u32,
    ) -> Result<MessagesPageResult, HostError>;

    fn contacts_search(&self, query: &str, limit: u32) -> Result<ContactsSearchResult, HostError>;

    /// Reads one attachment only when it belongs to a message inside `scope`. Orphan attachments
    /// and contact photos are not message media and are reported as not found.
    fn media(&self, attachment_id: &str, scope: &MediaScope) -> Result<PluginMedia, HostError>;
}

/// Reads through the live session. Each method reports what it cannot yet serve, so the broker
/// fails closed instead of returning partial data.
pub struct SessionDataSource {
    session: Arc<Session>,
}

impl SessionDataSource {
    pub fn new(session: Arc<Session>) -> Self {
        Self { session }
    }
}

impl PluginDataSource for SessionDataSource {
    fn conversations(
        &self,
        _limit: u32,
        _cursor: Option<&str>,
    ) -> Result<ConversationsListResult, HostError> {
        // Missing on Session: a read-only conversation list without the preview text. The
        // snapshot path needs a Head and notification preferences this layer does not hold.
        Err(not_yet_available())
    }

    fn messages_page(
        &self,
        conversation_id: &str,
        before: Option<&str>,
        limit: u32,
    ) -> Result<MessagesPageResult, HostError> {
        // Missing on Session: a newest-page read without an anchor message id.
        let Some(before) = before else {
            return Err(not_yet_available());
        };
        let page = self
            .session
            .history_page(conversation_id, before)
            .map_err(|_| read_failed())?;
        let total = page.messages.len();
        let limit = limit as usize;
        let skip = total.saturating_sub(limit);
        let items: Vec<_> = page
            .messages
            .iter()
            .skip(skip)
            .map(|message| {
                dto::message(MessageSource {
                    id: message.id.clone(),
                    conversation_id: conversation_id.to_owned(),
                    outgoing: message.sender == MessageSender::SelfSent,
                    sender_address: message.sender_address.clone(),
                    body: message.body.clone(),
                    sent_at: message.timestamp.clone(),
                    attachments: message
                        .attachments
                        .iter()
                        .map(|attachment| AttachmentSource {
                            id: attachment.id.clone(),
                            name: attachment.name.clone(),
                            media_type: attachment.media_type.clone(),
                            byte_size: attachment.byte_size,
                            ready: attachment.state == AttachmentStateDto::Ready,
                        })
                        .collect(),
                })
            })
            .collect();
        let next_before = (page.has_more || skip > 0)
            .then(|| items.first().map(|item| item.id.clone()))
            .flatten();
        Ok(MessagesPageResult { items, next_before })
    }

    fn contacts_search(
        &self,
        _query: &str,
        _limit: u32,
    ) -> Result<ContactsSearchResult, HostError> {
        // Missing on Session: a contact search returning plugin contact fields. The contacts
        // page helpers are crate-private and return the desktop shape.
        Err(not_yet_available())
    }

    fn media(&self, attachment_id: &str, scope: &MediaScope) -> Result<PluginMedia, HostError> {
        if let MediaScope::Conversation(conversation_id) = scope {
            let conversation = ConversationId::from_str(conversation_id)
                .map_err(|_| host_error(HostErrorCode::InvalidArgs, "Conversation is invalid."))?;
            let belongs = self
                .session
                .attachment_in_conversation(attachment_id, conversation)
                .map_err(|_| read_failed())?;
            if !belongs {
                return Err(host_error(HostErrorCode::NotFound, "Attachment not found."));
            }
        }
        // Missing on Session: a membership check for `AnyMessage` (orphans and contact photos are
        // excluded), and reading verified attachment bytes. `save_attachment` writes to a path and
        // the plaintext handle is not exposed, so no bytes can leave the session. Until both exist,
        // every scope fails closed.
        Err(not_yet_available())
    }
}

fn not_yet_available() -> HostError {
    host_error(
        HostErrorCode::Unavailable,
        "This data is not available yet.",
    )
}

fn read_failed() -> HostError {
    host_error(HostErrorCode::Unavailable, "The vault could not be read.")
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use peppy_plugin_api::MediaType;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    /// What an attachment belongs to, as the fixture vault records it.
    #[derive(Clone, Debug)]
    pub enum MediaOwner {
        Message { conversation: String },
        Orphan,
        ContactPhoto,
    }

    /// Canned data for broker tests. `on_call` runs inside every read, so a test can change
    /// the broker's state at the exact point a blocking step is in flight.
    #[derive(Default)]
    pub struct FixtureDataSource {
        pub messages: Vec<MessagesPageResult>,
        pub media_owners: BTreeMap<String, MediaOwner>,
        pub on_call: Mutex<Option<Box<dyn FnMut() + Send>>>,
    }

    impl FixtureDataSource {
        fn hook(&self) {
            if let Some(hook) = self.on_call.lock().unwrap().as_mut() {
                hook();
            }
        }
    }

    impl PluginDataSource for FixtureDataSource {
        fn conversations(
            &self,
            _limit: u32,
            _cursor: Option<&str>,
        ) -> Result<ConversationsListResult, HostError> {
            self.hook();
            Ok(ConversationsListResult {
                items: vec![dto::conversation("c1".into(), "Family", 2, true, None)],
                next_cursor: None,
            })
        }

        fn messages_page(
            &self,
            _conversation_id: &str,
            _before: Option<&str>,
            _limit: u32,
        ) -> Result<MessagesPageResult, HostError> {
            self.hook();
            Ok(self
                .messages
                .first()
                .cloned()
                .unwrap_or(MessagesPageResult {
                    items: Vec::new(),
                    next_before: None,
                }))
        }

        fn contacts_search(
            &self,
            _query: &str,
            _limit: u32,
        ) -> Result<ContactsSearchResult, HostError> {
            self.hook();
            Ok(ContactsSearchResult { items: Vec::new() })
        }

        fn media(&self, attachment_id: &str, scope: &MediaScope) -> Result<PluginMedia, HostError> {
            self.hook();
            let allowed = match (self.media_owners.get(attachment_id), scope) {
                (Some(MediaOwner::Message { .. }), MediaScope::AnyMessage) => true,
                (Some(MediaOwner::Message { conversation }), MediaScope::Conversation(open)) => {
                    conversation == open
                }
                _ => false,
            };
            if !allowed {
                return Err(host_error(HostErrorCode::NotFound, "Attachment not found."));
            }
            Ok(PluginMedia {
                attachment_id: attachment_id.to_owned(),
                media_type: MediaType::Png,
                byte_size: 4,
                bytes_base64: "iVBORw==".to_owned(),
            })
        }
    }
}
