//! Sanitized plugin DTOs. Mapping starts from the fields a plugin may see and copies nothing
//! else: one-time codes, mirrored notification content, file paths, gateway ids and SIM data are
//! never part of these inputs, so they cannot reach a plugin.
use peppy_plugin_api::{
    HostError, HostErrorCode, MediaType, MessageDirection, PluginAttachment, PluginConversation,
    PluginMessage,
};

pub(super) fn host_error(code: HostErrorCode, message: &str) -> HostError {
    HostError {
        code,
        message: message.to_owned(),
    }
}

/// The plugin-visible fields of a message, already read from the session.
pub struct MessageSource {
    pub id: String,
    pub conversation_id: String,
    pub outgoing: bool,
    pub sender_address: Option<String>,
    pub body: String,
    pub sent_at: String,
    pub attachments: Vec<AttachmentSource>,
}

pub struct AttachmentSource {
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

pub fn message(source: MessageSource) -> PluginMessage {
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
        let dto = message(MessageSource {
            id: "m1".into(),
            conversation_id: "c1".into(),
            outgoing: false,
            sender_address: Some("+15550001111".into()),
            body: "hello".into(),
            sent_at: "2026-12-04T10:00:00Z".into(),
            attachments: vec![AttachmentSource {
                id: "a1".into(),
                name: "../../secret/photo.png".into(),
                media_type: "image/png".into(),
                byte_size: 12,
                ready: true,
            }],
        });
        let json = serde_json::to_value(&dto).unwrap();
        let text = json.to_string();
        assert!(!text.contains("secret/"));
        assert!(!text.contains("senderName"));
        assert!(!text.contains("oneTimeCode"));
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
