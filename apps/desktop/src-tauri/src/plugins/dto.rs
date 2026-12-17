//! Sanitized plugin DTOs. Mapping starts from the fields a plugin may see and copies nothing
//! else: one-time codes, mirrored notification content, file paths, gateway ids and SIM data are
//! never part of these inputs, so they cannot reach a plugin.
use crate::dto::{AttachmentStateDto, MessageSender, MessageView};
use peppy_plugin_api::{
    HostError, HostErrorCode, MediaType, MessageDirection, MessagesPageResult, PluginAttachment,
    PluginConversation, PluginMessage,
};

/// What replaces a detected one-time code wherever it appears in a message body.
pub(super) const CODE_MARKER: &str = "[code hidden]";

pub(super) fn host_error(code: HostErrorCode, message: &str) -> HostError {
    HostError {
        code,
        message: message.to_owned(),
    }
}

/// Replaces control and bidirectional-format characters with spaces. The approval dialog and the
/// phone show a plugin name through this one function, so both show the same text.
pub(super) fn safe_dialog_text(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_control()
                || matches!(
                    c,
                    '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
            {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// The plugin-visible fields of a message, already read from the session.
struct MessageSource {
    pub id: String,
    pub conversation_id: String,
    pub outgoing: bool,
    pub sender_address: Option<String>,
    pub body: String,
    pub sent_at: String,
    pub attachments: Vec<AttachmentSource>,
}

struct AttachmentSource {
    pub id: String,
    pub name: String,
    pub media_type: String,
    pub byte_size: u64,
    pub ready: bool,
}

pub fn conversation(
    id: String,
    title: &str,
    unread: u64,
    group: bool,
    last_activity_at: Option<String>,
) -> PluginConversation {
    PluginConversation {
        id,
        title: sanitize_text(title),
        unread: u32::try_from(unread).unwrap_or(u32::MAX),
        group,
        last_activity_at,
        source: None,
    }
}

#[derive(Debug)]
/// A message a plugin may see, and the only message type the desktop hands to a plugin path. Its
/// field is private and `from_view` is its only constructor, so a raw `PluginMessage` cannot reach
/// the data source, the broker or a RenderContext without going through the redaction in
/// `from_view`. `PluginMessage` itself has public fields in `peppy-plugin-api`; this newtype is the
/// desktop-side guarantee. The only way to build a `PluginMessage` for a plugin: every path
/// (`messages.page`, a direct read, message-action and render contexts) comes through `from_view`,
/// which hides the detected one-time code in the body and copies nothing else host-only.
pub(crate) struct PluginSafeMessage(PluginMessage);

impl PluginSafeMessage {
    pub(super) fn from_view(conversation_id: &str, view: &MessageView) -> Self {
        let body = match view
            .one_time_code
            .as_deref()
            .filter(|code| !code.is_empty())
        {
            Some(code) => view.body.replace(code, CODE_MARKER),
            None => view.body.clone(),
        };
        Self(build(MessageSource {
            id: view.id.clone(),
            conversation_id: conversation_id.to_owned(),
            outgoing: view.sender == MessageSender::SelfSent,
            sender_address: view.sender_address.clone(),
            body,
            sent_at: view.timestamp.clone(),
            attachments: view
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
        }))
    }

    pub(crate) fn into_plugin(self) -> PluginMessage {
        self.0
    }

    pub(super) fn as_plugin(&self) -> &PluginMessage {
        &self.0
    }
}

/// One page of plugin messages, oldest first. Every item came through `PluginSafeMessage::from_view`.
pub(crate) struct SafeMessagePage {
    pub(crate) items: Vec<PluginSafeMessage>,
    pub(crate) next_before: Option<String>,
}

impl SafeMessagePage {
    pub(crate) fn into_wire(self) -> MessagesPageResult {
        MessagesPageResult {
            items: self
                .items
                .into_iter()
                .map(PluginSafeMessage::into_plugin)
                .collect(),
            next_before: self.next_before,
        }
    }
}

fn build(source: MessageSource) -> PluginMessage {
    PluginMessage {
        id: source.id,
        conversation_id: source.conversation_id,
        direction: if source.outgoing {
            MessageDirection::Outgoing
        } else {
            MessageDirection::Incoming
        },
        sender_name: None,
        sender_address: source.sender_address.map(|address| sanitize_text(&address)),
        body: source.body,
        sent_at: source.sent_at,
        attachments: source.attachments.into_iter().map(attachment).collect(),
        source: None,
    }
}

fn attachment(source: AttachmentSource) -> PluginAttachment {
    PluginAttachment {
        id: source.id,
        name: attachment_name(&source.name),
        media_type: source.media_type,
        byte_size: u32::try_from(source.byte_size).unwrap_or(u32::MAX),
        available: source.ready,
    }
}

/// Maps a stored media type to the raster types a plugin may receive.
pub fn media_type(raw: &str) -> Option<MediaType> {
    match raw {
        "image/png" => Some(MediaType::Png),
        "image/jpeg" => Some(MediaType::Jpeg),
        "image/webp" => Some(MediaType::Webp),
        "image/gif" => Some(MediaType::Gif),
        _ => None,
    }
}

/// Keeps only the final path component, so no directory structure reaches a plugin.
pub fn attachment_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned = sanitize_text(base);
    if cleaned.trim().is_empty() {
        "attachment".to_owned()
    } else {
        cleaned
    }
}

/// Removes control characters from single-line fields.
pub fn sanitize_text(raw: &str) -> String {
    raw.chars()
        .filter(|character| !character.is_control())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_dto_has_only_the_plugin_visible_fields() {
        let mut view = super::redaction_tests::view_with_code();
        view.one_time_code = None;
        view.body = "hello".into();
        view.time_fallback = Some(peppy_desktop_api::MessageTimeFallbackView {
            at: "1234".into(),
            kind: peppy_desktop_api::MessageTimeFallbackKind::Sent,
        });
        view.sender = MessageSender::Other;
        view.attachments = vec![crate::dto::AttachmentView {
            id: "a1".into(),
            name: "../../secret/photo.png".into(),
            media_type: "image/png".into(),
            byte_size: 12,
            state: AttachmentStateDto::Ready,
            error: None,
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
        }];
        let dto = PluginSafeMessage::from_view("c1", &view).into_plugin();
        let json = serde_json::to_value(&dto).unwrap();
        let text = json.to_string();
        assert!(!text.contains("secret/"));
        assert!(!text.contains("senderName"));
        assert!(!text.contains("oneTimeCode"));
        assert!(!text.contains("timeFallback"));
        assert!(!text.contains("gateway"));
        assert_eq!(json["attachments"][0]["name"], "photo.png");
        assert_eq!(json["attachments"][0]["available"], true);
        assert_eq!(json["direction"], "incoming");
    }

    #[test]
    fn attachment_names_are_basenames_and_never_empty() {
        assert_eq!(attachment_name("C:\\Users\\x\\a.jpg"), "a.jpg");
        assert_eq!(attachment_name("   "), "attachment");
        assert_eq!(attachment_name("bad\u{0007}name.png"), "badname.png");
    }

    #[test]
    fn only_raster_media_types_map() {
        assert!(media_type("image/gif").is_some());
        assert!(media_type("image/svg+xml").is_none());
        assert!(media_type("application/pdf").is_none());
    }
}

#[cfg(test)]
pub(in crate::plugins) mod redaction_tests {
    use super::*;
    const CODE: &str = "482913";

    /// An incoming message whose body carries a detected one-time code.
    pub(in crate::plugins) fn view_with_code() -> MessageView {
        MessageView {
            network: None,
            network_placeholder: None,
            id: "m1".into(),
            revision: "1".into(),
            sender: MessageSender::Other,
            sender_address: Some("+15550001111".into()),
            sender_name: None,
            body: format!("Your verification code is {CODE}. Don't share it."),
            one_time_code: Some(CODE.into()),
            timestamp: "1767517200000".into(),
            ordered_at: None,
            status: None,
            status_at: None,
            time_fallback: None,
            group_hint: None,
            attachments: Vec::new(),
            transport: None,
            subject: None,
            participants: None,
            rcs_reported: false,
            send_cancellation: None,
            send_recovery: None,
            sent_again: None,
            reactions: None,
            own_reaction_request: None,
            reactable: None,
            reply_to: None,
        }
    }

    #[test]
    fn ordering_time_is_not_exposed_to_plugins() {
        let mut view = view_with_code();
        view.timestamp.clear();
        view.ordered_at = Some("1700000000000".into());
        let plugin = PluginSafeMessage::from_view("conversation", &view).into_plugin();
        let json = serde_json::to_value(&plugin).unwrap();
        assert_eq!(json["sentAt"], "");
        assert!(json.get("orderedAt").is_none());
    }

    #[test]
    fn from_view_hides_every_occurrence_of_the_detected_code_and_nothing_else() {
        let mut view = view_with_code();
        view.body = format!("{CODE} is your code; again {CODE}.");
        let message = PluginSafeMessage::from_view("c1", &view).into_plugin();
        assert_eq!(
            message.body,
            "[code hidden] is your code; again [code hidden]."
        );
        let plain = PluginSafeMessage::from_view("c1", &view_with_code()).into_plugin();
        assert_eq!(
            plain.body,
            "Your verification code is [code hidden]. Don't share it."
        );
        assert_eq!(plain.id, "m1");
        assert_eq!(plain.conversation_id, "c1");
    }

    #[test]
    fn serialized_message_has_neither_the_code_nor_its_field() {
        let json = serde_json::to_string(
            &PluginSafeMessage::from_view("c1", &view_with_code()).into_plugin(),
        )
        .unwrap();
        assert!(!json.contains(CODE));
        assert!(!json.contains("oneTimeCode"));
    }

    /// Every plugin DTO serializer, fed the most sensitive inputs it can receive, must not carry a
    /// host-only value or key.
    #[test]
    fn every_plugin_dto_is_free_of_host_only_canaries() {
        let mut view = view_with_code();
        view.attachments = vec![crate::dto::AttachmentView {
            id: "a1".into(),
            name: "/Users/secret/gateway/notification.png".into(),
            media_type: "image/png".into(),
            byte_size: 12,
            state: AttachmentStateDto::Ready,
            error: None,
            preview_url: Some("file:///Users/secret/sim/preview.png".into()),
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
        }];
        let contact = peppy_client_core::LocalSearchHit::Contact {
            book_id: "book-secret-1".into(),
            contact_id: "contact-1".into(),
            title: "Ada".into(),
            subtitle: "Work".into(),
            phones: vec!["+15550001111".into()],
            phone_count: 1,
            organization: Some("Acme".into()),
            book_label: Some("gateway SIM 2".into()),
            photo_attachment_id: Some("photo-secret-9".into()),
            match_field: None,
            match_snippet: None,
        };
        let outputs = [
            (
                "message",
                serde_json::to_value(PluginSafeMessage::from_view("c1", &view).into_plugin())
                    .unwrap(),
            ),
            (
                "conversation",
                serde_json::to_value(conversation("c1".into(), "Family", 2, true, None)).unwrap(),
            ),
            (
                "contact",
                serde_json::to_value(super::super::data_source::plugin_contact(&contact).unwrap())
                    .unwrap(),
            ),
        ];
        let forbidden_values = [CODE, "/Users/", "secret", "gateway", "SIM", "file://"];
        let forbidden_keys = [
            "oneTimeCode",
            "senderName",
            "gateway",
            "sim",
            "notificationText",
            "deviceId",
            "photoAttachmentId",
            "bookLabel",
        ];
        for (name, json) in outputs {
            let text = json.to_string();
            for value in forbidden_values {
                assert!(!text.contains(value), "{name} carries {value:?}: {text}");
            }
            for key in forbidden_keys {
                assert!(
                    !text.contains(&format!("\"{key}\"")),
                    "{name} has key {key}: {text}"
                );
            }
        }
    }
}

#[cfg(test)]
mod sanitiser_tests {
    use super::safe_dialog_text;

    #[test]
    fn dialog_text_replaces_controls_and_direction_marks_and_keeps_letters() {
        assert_eq!(safe_dialog_text("a\u{061c}b"), "a b");
        assert_eq!(safe_dialog_text("\u{200e}x\u{200f}"), " x ");
        assert_eq!(safe_dialog_text("n\u{0001}m"), "n m");
        assert_eq!(
            safe_dialog_text("\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}"),
            "     "
        );
        assert_eq!(safe_dialog_text("\u{2066}\u{2067}\u{2068}\u{2069}"), "    ");
        assert_eq!(safe_dialog_text("שלום"), "שלום");
        assert_eq!(safe_dialog_text("مرحبا"), "مرحبا");
    }
}
