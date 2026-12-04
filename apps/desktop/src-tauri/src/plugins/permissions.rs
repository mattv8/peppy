//! Grant checks for each host method. Each check runs before any data is read.
use super::dto::host_error;
use peppy_plugin_api::{CallContext, HostError, HostErrorCode, Permission};
/// Granted permissions for one instance. A list: `Permission` has no ordering or hashing.
pub type Grants = Vec<Permission>;

fn denied() -> HostError {
    host_error(
        HostErrorCode::PermissionDenied,
        "This plugin does not have permission for that.",
    )
}

pub fn require(granted: &Grants, permission: Permission) -> Result<(), HostError> {
    if granted.contains(&permission) {
        Ok(())
    } else {
        Err(denied())
    }
}

/// `messages:read:all` reads any conversation. `messages:read:open` reads only the conversation
/// the call's surface is showing.
pub fn check_messages(
    granted: &Grants,
    ctx: &CallContext,
    conversation_id: &str,
) -> Result<(), HostError> {
    if granted.contains(&Permission::MessagesReadAll) {
        return Ok(());
    }
    if granted.contains(&Permission::MessagesReadOpen)
        && ctx.conversation_id.as_deref() == Some(conversation_id)
    {
        return Ok(());
    }
    Err(denied())
}

/// Which attachments a media read may reach. Media is only reachable through a message the plugin
/// may read: `AnyMessage` requires the data source to confirm the attachment belongs to a message,
/// which excludes orphan attachments and contact photos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaScope {
    AnyMessage,
    Conversation(String),
}

pub fn media_scope(granted: &Grants, ctx: &CallContext) -> Result<MediaScope, HostError> {
    require(granted, Permission::MediaRead)?;
    if granted.contains(&Permission::MessagesReadAll) {
        return Ok(MediaScope::AnyMessage);
    }
    match (
        granted.contains(&Permission::MessagesReadOpen),
        ctx.conversation_id.as_ref(),
    ) {
        (true, Some(conversation)) => Ok(MediaScope::Conversation(conversation.clone())),
        _ => Err(denied()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_plugin_api::{SurfaceKind, SurfaceRef};

    fn ctx(conversation: Option<&str>) -> CallContext {
        CallContext {
            plugin_id: "com.example.notes".into(),
            instance: 1,
            generation: 1,
            surface: Some(SurfaceRef {
                kind: SurfaceKind::ConversationTab,
                id: "notes".into(),
            }),
            conversation_id: conversation.map(str::to_owned),
            message_id: None,
        }
    }

    fn grants(items: &[Permission]) -> Grants {
        items.to_vec()
    }

    #[test]
    fn open_permission_applies_only_to_the_open_conversation() {
        let open = grants(&[Permission::MessagesReadOpen]);
        assert!(check_messages(&open, &ctx(Some("c1")), "c1").is_ok());
        assert_eq!(
            check_messages(&open, &ctx(Some("c1")), "c2")
                .unwrap_err()
                .code,
            HostErrorCode::PermissionDenied
        );
        assert_eq!(
            check_messages(&open, &ctx(None), "c1").unwrap_err().code,
            HostErrorCode::PermissionDenied
        );
    }

    #[test]
    fn read_all_permission_reads_any_conversation() {
        let all = grants(&[Permission::MessagesReadAll]);
        assert!(check_messages(&all, &ctx(None), "c9").is_ok());
    }

    #[test]
    fn every_method_is_refused_without_its_grant() {
        let none = Grants::new();
        assert_eq!(
            require(&none, Permission::ConversationsList)
                .unwrap_err()
                .code,
            HostErrorCode::PermissionDenied
        );
        assert_eq!(
            require(&none, Permission::ContactsRead).unwrap_err().code,
            HostErrorCode::PermissionDenied
        );
        assert_eq!(
            require(&none, Permission::Storage).unwrap_err().code,
            HostErrorCode::PermissionDenied
        );
        assert_eq!(
            media_scope(&none, &ctx(Some("c1"))).unwrap_err().code,
            HostErrorCode::PermissionDenied
        );
    }

    #[test]
    fn media_needs_media_grant_and_a_readable_message_scope() {
        let media_only = grants(&[Permission::MediaRead]);
        assert_eq!(
            media_scope(&media_only, &ctx(Some("c1"))).unwrap_err().code,
            HostErrorCode::PermissionDenied
        );
        let open = grants(&[Permission::MediaRead, Permission::MessagesReadOpen]);
        assert_eq!(
            media_scope(&open, &ctx(Some("c1"))).unwrap(),
            MediaScope::Conversation("c1".to_owned())
        );
        let all = grants(&[Permission::MediaRead, Permission::MessagesReadAll]);
        assert_eq!(
            media_scope(&all, &ctx(None)).unwrap(),
            MediaScope::AnyMessage
        );
    }
}
