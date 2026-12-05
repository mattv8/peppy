//! Read-only vault data for host methods. The session-backed implementation calls only existing
//! read-only `Session` methods; anything the session cannot yet provide returns `unavailable`.
use super::dto::{self, host_error, PluginSafeMessage, SafeMessagePage};
use super::permissions::MediaScope;
use crate::session::Session;
use base64::{engine::general_purpose::STANDARD, Engine};
use peppy_client_core::{ConversationId, LocalSearchHit};
use peppy_plugin_api::{
    ContactsSearchResult, ConversationsListResult, HostError, HostErrorCode, PluginContact,
    PluginContactPhone, PluginMedia,
};
use std::str::FromStr;
use std::sync::Arc;

/// Largest decoded media a plugin receives.
const MAX_MEDIA_BYTES: u64 = 1024 * 1024;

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
    ) -> Result<SafeMessagePage, HostError>;

    fn contacts_search(&self, query: &str, limit: u32) -> Result<ContactsSearchResult, HostError>;

    /// Reads the one message a clicked message action refers to. It must belong to
    /// `conversation_id`; anything else is `not_found`.
    fn message(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<PluginSafeMessage, HostError>;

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
    /// The cursor is the offset of the next row. Rows are metadata only: no message text.
    fn conversations(
        &self,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<ConversationsListResult, HostError> {
        let offset = match cursor {
            None => 0,
            Some(raw) => raw
                .parse::<usize>()
                .map_err(|_| invalid("The conversation cursor is invalid."))?,
        };
        let page = self
            .session
            .plugin_conversation_page(offset, limit as usize)
            .map_err(|_| read_failed())?;
        let items: Vec<_> = page
            .rows
            .iter()
            .map(|row| dto::conversation(row.id.clone(), &row.title, row.unread, row.group, None))
            .collect();
        let next = offset + items.len();
        Ok(ConversationsListResult {
            items,
            next_cursor: (next < page.total).then(|| next.to_string()),
        })
    }

    /// Without `before`, the newest page; with it, the page of messages older than that anchor.
    fn messages_page(
        &self,
        conversation_id: &str,
        before: Option<&str>,
        limit: u32,
    ) -> Result<SafeMessagePage, HostError> {
        let limit = limit as usize;
        let page = match before {
            Some(before) => self.session.history_page(conversation_id, before),
            None => self.session.newest_history_page(conversation_id, limit),
        }
        .map_err(|_| read_failed())?;
        let total = page.messages.len();
        let skip = total.saturating_sub(limit);
        let items: Vec<PluginSafeMessage> = page
            .messages
            .iter()
            .skip(skip)
            .map(|message| PluginSafeMessage::from_view(conversation_id, message))
            .collect();
        let next_before = (page.has_more || skip > 0)
            .then(|| items.first().map(|item| item.as_plugin().id.clone()))
            .flatten();
        Ok(SafeMessagePage { items, next_before })
    }

    fn message(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> Result<PluginSafeMessage, HostError> {
        let message = self
            .session
            .plugin_message(conversation_id, message_id)
            .map_err(|error| match error.code {
                "invalid-request" => invalid("The message reference is invalid."),
                _ => read_failed(),
            })?
            .ok_or_else(|| host_error(HostErrorCode::NotFound, "Message not found."))?;
        Ok(PluginSafeMessage::from_view(conversation_id, &message))
    }

    fn contacts_search(&self, query: &str, limit: u32) -> Result<ContactsSearchResult, HostError> {
        let hits = self
            .session
            .contact_search_hits(query, limit as usize)
            .map_err(|_| read_failed())?;
        Ok(ContactsSearchResult {
            items: hits.iter().filter_map(plugin_contact).collect(),
        })
    }

    fn media(&self, attachment_id: &str, scope: &MediaScope) -> Result<PluginMedia, HostError> {
        let in_scope = match scope {
            MediaScope::AnyMessage => self.session.attachment_in_any_message(attachment_id),
            MediaScope::Conversation(conversation_id) => {
                let conversation = ConversationId::from_str(conversation_id).map_err(|_| {
                    host_error(HostErrorCode::InvalidArgs, "Conversation is invalid.")
                })?;
                self.session
                    .attachment_in_conversation(attachment_id, conversation)
            }
        }
        .map_err(|_| read_failed())?;
        if !in_scope {
            return Err(host_error(HostErrorCode::NotFound, "Attachment not found."));
        }
        let (raw_type, bytes) = self
            .session
            .attachment_plaintext(attachment_id, MAX_MEDIA_BYTES)
            .map_err(|_| read_failed())?
            .ok_or_else(|| {
                host_error(
                    HostErrorCode::Unavailable,
                    "This attachment is not available.",
                )
            })?;
        let media_type = dto::media_type(&raw_type)
            .ok_or_else(|| host_error(HostErrorCode::NotFound, "Attachment not found."))?;
        Ok(PluginMedia {
            attachment_id: attachment_id.to_owned(),
            media_type,
            byte_size: bytes.len() as u32,
            bytes_base64: STANDARD.encode(&bytes),
        })
    }
}

/// The plugin view of a contact hit. Hits of other kinds have no contact fields to expose.
pub(super) fn plugin_contact(hit: &LocalSearchHit) -> Option<PluginContact> {
    let LocalSearchHit::Contact {
        contact_id,
        title,
        phones,
        organization,
        ..
    } = hit
    else {
        return None;
    };
    Some(PluginContact {
        id: contact_id.clone(),
        display_name: dto::sanitize_text(title),
        phones: phones
            .iter()
            .map(|number| PluginContactPhone {
                number: number.clone(),
                label: None,
            })
            .collect(),
        emails: Vec::new(),
        organization: organization.as_deref().map(dto::sanitize_text),
    })
}

fn invalid(message: &str) -> HostError {
    host_error(HostErrorCode::InvalidArgs, message)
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
        /// When set, `messages_page` returns one message in the requested conversation.
        pub page_messages: bool,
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
            conversation_id: &str,
            _before: Option<&str>,
            _limit: u32,
        ) -> Result<SafeMessagePage, HostError> {
            self.hook();
            let items = if self.page_messages {
                let view = crate::plugins::dto::redaction_tests::view_with_code();
                vec![PluginSafeMessage::from_view(conversation_id, &view)]
            } else {
                Vec::new()
            };
            Ok(SafeMessagePage {
                items,
                next_before: None,
            })
        }

        fn contacts_search(
            &self,
            _query: &str,
            _limit: u32,
        ) -> Result<ContactsSearchResult, HostError> {
            self.hook();
            Ok(ContactsSearchResult { items: Vec::new() })
        }

        fn message(
            &self,
            _conversation_id: &str,
            _message_id: &str,
        ) -> Result<PluginSafeMessage, HostError> {
            self.hook();
            Err(host_error(HostErrorCode::NotFound, "Message not found."))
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

#[cfg(test)]
mod session_reads {
    use super::*;
    use crate::media::tests::sample_png;
    use crate::tests::{fixture_at, open, unlock};
    use peppy_client_core::{AttachmentId, Direction, MessageId, MmsAcquisitionInput, MmsSource};
    use peppy_plugin_api::MediaType;

    fn code_of<T: std::fmt::Debug>(result: Result<T, HostError>) -> HostErrorCode {
        result.unwrap_err().code
    }

    /// Receives one MMS with a PNG part from `sender`; returns its conversation and attachment IDs.
    fn receive_png(
        session: &Session,
        dir: &std::path::Path,
        name: &str,
        sender: &str,
    ) -> (String, String) {
        receive_with_body(session, dir, name, sender, &format!("body {name}"))
    }

    /// Receives one MMS with a PNG part and the given body.
    fn receive_with_body(
        session: &Session,
        dir: &std::path::Path,
        name: &str,
        sender: &str,
        body: &str,
    ) -> (String, String) {
        let source = dir.join(format!("{name}.png"));
        std::fs::write(&source, sample_png(1, 1)).unwrap();
        let attachment = session.prepare_attachment(&source).unwrap();
        let id: AttachmentId = attachment.id.parse().unwrap();
        let acquisition = session
            .client
            .begin_mms_acquisition(MmsAcquisitionInput {
                source: MmsSource {
                    source_generation: "plugin-read-test".into(),
                    subscription_id: "sim-1".into(),
                    provider_message_id: name.into(),
                    provider_thread_id: Some(format!("{name}-thread")),
                },
                direction: Direction::Incoming,
                sender_address: Some(sender.into()),
                recipients: vec![],
                subject: None,
                body: body.to_owned(),
                imported: false,
                observed_at_ms: 1,
                provider_read: None,
                transaction_id: None,
            })
            .unwrap();
        session
            .client
            .set_mms_acquisition_part(&acquisition.acquisition_id, "part-0", id)
            .unwrap();
        let conversation = session
            .client
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap()
            .conversation_id;
        (conversation.to_string(), attachment.id)
    }

    #[test]
    fn conversations_are_paged_and_the_newest_page_returns_received_messages() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = Arc::new(open(&fixture, &fixture.binding, &[]));
        unlock(&session, &fixture);
        assert!(session
            .plugin_conversation_page(0, 10)
            .unwrap()
            .rows
            .is_empty());
        let dir = fixture.dir.path();
        let (first, _) = receive_png(&session, dir, "first", "+12025550123");
        let (second, _) = receive_png(&session, dir, "second", "+12025550199");
        let source = SessionDataSource::new(Arc::clone(&session));

        let first_page = source.conversations(1, None).unwrap();
        assert_eq!(first_page.items.len(), 1);
        let cursor = first_page.next_cursor.clone().expect("a second row");
        let second_page = source.conversations(1, Some(&cursor)).unwrap();
        assert_eq!(second_page.items.len(), 1);
        assert_eq!(second_page.next_cursor, None);
        let mut ids: Vec<_> = first_page
            .items
            .iter()
            .chain(&second_page.items)
            .map(|item| item.id.clone())
            .collect();
        ids.sort();
        let mut expected = vec![first.clone(), second];
        expected.sort();
        assert_eq!(ids, expected);
        assert_eq!(
            code_of(source.conversations(1, Some("not-a-number"))),
            HostErrorCode::InvalidArgs
        );

        let page = source.messages_page(&first, None, 10).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].as_plugin().body, "body first");
        assert_eq!(page.items[0].as_plugin().conversation_id, first);
        assert_eq!(page.items[0].as_plugin().attachments.len(), 1);
    }

    #[test]
    fn one_time_codes_are_hidden_on_every_message_read() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = Arc::new(open(&fixture, &fixture.binding, &[]));
        unlock(&session, &fixture);
        let body = "Your verification code is 482913. Don't share it.";
        let hidden = "Your verification code is [code hidden]. Don't share it.";
        let (conversation, _) =
            receive_with_body(&session, fixture.dir.path(), "otp", "+12025550123", body);
        let source = SessionDataSource::new(Arc::clone(&session));

        let page = source.messages_page(&conversation, None, 10).unwrap();
        assert_eq!(page.items[0].as_plugin().body, hidden);
        let message_id = page.items[0].as_plugin().id.clone();
        let read = source.message(&conversation, &message_id).unwrap();
        assert_eq!(read.as_plugin().body, hidden);
        for json in [
            serde_json::to_string(&page.into_wire()).unwrap(),
            serde_json::to_string(&read.into_plugin()).unwrap(),
        ] {
            assert!(
                !json.contains("482913"),
                "the code reached the plugin: {json}"
            );
            assert!(!json.contains("oneTimeCode"));
        }
    }

    #[test]
    fn a_single_message_is_read_only_inside_its_own_conversation() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = Arc::new(open(&fixture, &fixture.binding, &[]));
        unlock(&session, &fixture);
        let dir = fixture.dir.path();
        let (first, _) = receive_png(&session, dir, "first", "+12025550123");
        let (second, _) = receive_png(&session, dir, "second", "+12025550199");
        let source = SessionDataSource::new(Arc::clone(&session));
        let message_id = source.messages_page(&first, None, 10).unwrap().items[0]
            .as_plugin()
            .id
            .clone();

        let read = source.message(&first, &message_id).unwrap();
        assert_eq!(read.as_plugin().id, message_id);
        assert_eq!(read.as_plugin().body, "body first");
        assert_eq!(read.as_plugin().conversation_id, first);
        assert_eq!(
            code_of(source.message(&second, &message_id)),
            HostErrorCode::NotFound
        );
        assert_eq!(
            code_of(source.message(&first, &MessageId::new().to_string())),
            HostErrorCode::NotFound
        );
        assert_eq!(
            code_of(source.message(&first, "not-a-message-id")),
            HostErrorCode::InvalidArgs
        );
        assert_ne!(second, first);
    }

    #[test]
    fn media_is_read_only_for_message_attachments_in_scope() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = Arc::new(open(&fixture, &fixture.binding, &[]));
        unlock(&session, &fixture);
        let dir = fixture.dir.path();
        let (conversation, attachment) = receive_png(&session, dir, "photo", "+12025550123");
        let orphan_source = dir.join("orphan.png");
        std::fs::write(&orphan_source, sample_png(1, 1)).unwrap();
        let orphan = session.prepare_attachment(&orphan_source).unwrap().id;
        let source = SessionDataSource::new(Arc::clone(&session));
        let png = sample_png(1, 1);

        let media = source.media(&attachment, &MediaScope::AnyMessage).unwrap();
        assert_eq!(media.media_type, MediaType::Png);
        assert_eq!(media.byte_size as usize, png.len());
        assert_eq!(media.bytes_base64, STANDARD.encode(&png));
        assert!(source
            .media(&attachment, &MediaScope::Conversation(conversation.clone()))
            .is_ok());
        let other = ConversationId::new().to_string();
        assert_eq!(
            code_of(source.media(&attachment, &MediaScope::Conversation(other))),
            HostErrorCode::NotFound
        );
        assert_eq!(
            code_of(source.media(&orphan, &MediaScope::AnyMessage)),
            HostErrorCode::NotFound
        );
        assert_eq!(
            code_of(source.media(&orphan, &MediaScope::Conversation(conversation))),
            HostErrorCode::NotFound
        );
        // The session refuses to read past the cap, so no bytes leave for an oversize attachment.
        assert!(session
            .attachment_plaintext(&attachment, 4)
            .unwrap()
            .is_none());
    }

    #[test]
    fn contact_hits_map_to_plugin_fields_and_other_hits_are_dropped() {
        let contact = LocalSearchHit::Contact {
            book_id: "book".into(),
            contact_id: "contact-1".into(),
            title: "Ada Lovelace".into(),
            subtitle: String::new(),
            phones: vec!["+12025550123".into()],
            phone_count: 1,
            organization: Some("Analytical Engines".into()),
            book_label: None,
            photo_attachment_id: None,
            match_field: None,
            match_snippet: None,
        };
        let mapped = plugin_contact(&contact).unwrap();
        assert_eq!(mapped.id, "contact-1");
        assert_eq!(mapped.display_name, "Ada Lovelace");
        assert_eq!(mapped.phones[0].number, "+12025550123");
        assert!(mapped.emails.is_empty());
        assert_eq!(mapped.organization.as_deref(), Some("Analytical Engines"));

        // Enrichment (latest message, reply context) runs once per returned page row and never for
        // rows outside the page, so a page of two rows out of forty costs two enrichments.
        let summary = |index: usize| peppy_client_core::ConversationSummary {
            conversation_id: ConversationId::new(),
            unread_count: index as u64,
        };
        let page = peppy_client_core::ConversationPage {
            items: (0..2).map(summary).collect(),
            total: 40,
        };
        let mut enriched = Vec::new();
        let rows = crate::session::enrich_conversation_page(&page, |item| {
            enriched.push(item.unread_count);
            Ok(item.unread_count)
        })
        .unwrap();
        assert_eq!(rows, vec![0, 1]);
        assert_eq!(enriched, vec![0, 1]);
        let empty = peppy_client_core::ConversationPage {
            items: Vec::new(),
            total: 40,
        };
        let mut calls = 0;
        crate::session::enrich_conversation_page(&empty, |_| {
            calls += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(calls, 0);
        let conversation = LocalSearchHit::Conversation {
            conversation_id: "conversation-1".into(),
            title: "Family".into(),
            subtitle: String::new(),
        };
        assert!(plugin_contact(&conversation).is_none());
    }
}
