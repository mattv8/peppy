use super::*;

pub(super) fn is_contact_payload(payload: &PrivatePayload) -> bool {
    matches!(
        payload,
        PrivatePayload::ContactBookState { .. }
            | PrivatePayload::ContactUpserted { .. }
            | PrivatePayload::ContactRemoved { .. }
            | PrivatePayload::ContactBookDeleted { .. }
            | PrivatePayload::ContactBookDeletedMember { .. }
            | PrivatePayload::ContactEditRequest { .. }
            | PrivatePayload::ContactEditResult { .. }
            | PrivatePayload::ContactScanRequest { .. }
            | PrivatePayload::ContactScanResult { .. }
    )
}

pub(super) fn is_message_history_payload(payload: &PrivatePayload) -> bool {
    matches!(
        payload,
        PrivatePayload::MessageHistorySource { .. }
            | PrivatePayload::MessageHistoryRequest { .. }
            | PrivatePayload::MessageHistoryResult { .. }
            | PrivatePayload::MessageHistoryCancel { .. }
    )
}

/// Grouping-key domain, parts and terminality of a compactable payload.
#[allow(clippy::type_complexity)]
pub(super) fn compaction_group(
    payload: &PrivatePayload,
) -> Result<Option<(&'static [u8], Vec<Vec<u8>>, bool)>, Error> {
    let text = |value: &serde_json::Value, field: &'static str| -> Result<Vec<u8>, Error> {
        value
            .get(field)
            .and_then(serde_json::Value::as_str)
            .map(|v| v.as_bytes().to_vec())
            .ok_or(Error::InvalidRequest(field))
    };
    let target = |t: &NotificationTarget| {
        vec![
            t.source_device_id.as_bytes().to_vec(),
            t.notification_key.as_bytes().to_vec(),
            t.lifetime.as_bytes().to_vec(),
        ]
    };
    Ok(Some(match payload {
        PrivatePayload::RcsMediaState {
            message_id,
            attachment_index,
            ..
        } => (
            b"rcs-media-state" as &[u8],
            vec![
                message_id.to_string().into_bytes(),
                attachment_index.to_be_bytes().to_vec(),
            ],
            false,
        ),
        PrivatePayload::RcsMessageStatus { message_id, .. } => (
            b"rcs-message-status",
            vec![message_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::RcsMessageReported { message_id, .. } => (
            b"rcs-message-reported",
            vec![message_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::NotificationPosted { notification } => (
            b"notification" as &[u8],
            target(&notification.target),
            false,
        ),
        PrivatePayload::NotificationRemoved { target: t, .. } => (b"notification", target(t), true),
        // A dismissal is final for its lifetime (one per lifetime, never revised), so it is a
        // terminal root: the server expires it 90 days after arrival instead of keeping one
        // record per dismissed lifetime forever. A rebuilt reader only loses the presentation
        // flag for a lifetime still unremoved after 90 days; history never executes OS effects.
        PrivatePayload::NotificationDismiss { target: t } => {
            (b"notification-dismiss", target(t), true)
        }
        // One request per content version, executed at most once, so each is its own terminal
        // root; the version keeps a later request from superseding one not yet consumed.
        PrivatePayload::NotificationMarkRead {
            target: t,
            content_sequence,
            ..
        } => {
            let mut parts = target(t);
            parts.push(content_sequence.0.to_string().into_bytes());
            (b"notification-mark-read", parts, true)
        }
        // Each phone's status supersedes its earlier one. Standing state, not a terminal fact.
        PrivatePayload::NotificationDismissalStatus {
            source_device_id, ..
        } => (
            b"notification-dismissal-status",
            vec![source_device_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::AppFilter { filter, .. } => (
            b"app-filter",
            vec![
                filter.source_device_id.as_bytes().to_vec(),
                filter.package_name.as_bytes().to_vec(),
            ],
            false,
        ),
        PrivatePayload::ConversationFolder {
            conversation_id, ..
        } => (
            b"conversation-folder",
            vec![conversation_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::ConversationPin {
            conversation_id, ..
        } => (
            b"conversation-pin",
            vec![conversation_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::ConversationNickname {
            conversation_id, ..
        } => (
            b"conversation-nickname",
            vec![conversation_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::SenderBlocklist {
            writer_device_id, ..
        } => (
            b"sender-blocklist",
            vec![writer_device_id.as_bytes().to_vec()],
            false,
        ),
        PrivatePayload::SenderUnblockRequest { request_id, .. } => (
            b"sender-unblock-request",
            vec![request_id.to_string().into_bytes()],
            true,
        ),
        PrivatePayload::SenderUnblockResult { request_id, .. } => (
            b"sender-unblock-result",
            vec![request_id.to_string().into_bytes()],
            true,
        ),
        PrivatePayload::ReactionRequest { request_id, .. } => (
            b"reaction-request",
            vec![request_id.to_string().into_bytes()],
            true,
        ),
        PrivatePayload::ReactionResult { request_id, .. } => (
            b"reaction-result",
            vec![request_id.to_string().into_bytes()],
            true,
        ),
        PrivatePayload::GroupMemberChangeRequest { request_id, .. } => (
            b"group-member-change-request",
            vec![request_id.to_string().into_bytes()],
            true,
        ),
        PrivatePayload::GroupMemberChangeResult { request_id, .. } => (
            b"group-member-change-result",
            vec![request_id.to_string().into_bytes()],
            true,
        ),
        PrivatePayload::GroupNameChangeRequest { request_id, .. } => (
            b"group-name-change-request",
            vec![request_id.to_string().into_bytes()],
            true,
        ),
        PrivatePayload::GroupNameChangeResult { request_id, .. } => (
            b"group-name-change-result",
            vec![request_id.to_string().into_bytes()],
            true,
        ),
        PrivatePayload::MessageReactions { message_id, .. } => (
            b"message-reactions",
            vec![message_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::ConversationTone { seed, .. } => {
            (b"conversation-tone", vec![seed.as_bytes().to_vec()], false)
        }
        PrivatePayload::NetworkAccountState(state) => (
            b"network-account",
            vec![
                state.network.as_bytes().to_vec(),
                state.account_id.as_bytes().to_vec(),
            ],
            false,
        ),
        PrivatePayload::NetworkConversation(conversation) => (
            b"network-conversation",
            vec![conversation.conversation_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::NetworkReactions(reactions) => (
            b"network-reactions",
            vec![reactions.message_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::NetworkReadWatermark(watermark) => (
            b"network-read-watermark",
            vec![watermark.conversation_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::NetworkSendRequest(request) => (
            b"network-send-request",
            vec![request.request_id.to_string().into_bytes()],
            true,
        ),
        PrivatePayload::NetworkSendResult(result) => (
            b"network-send-result",
            vec![result.request_id.to_string().into_bytes()],
            true,
        ),
        PrivatePayload::NotificationPreferences { .. } => {
            (b"notification-preferences", vec![b"vault".to_vec()], false)
        }
        PrivatePayload::RcsConversationMetadata(metadata) => (
            b"rcs-conversation-metadata",
            vec![metadata.conversation_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::ConversationGroupMetadata(metadata) => (
            b"conversation-group-metadata",
            vec![metadata.conversation_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::RcsLinkStatus(status) => (
            b"rcs-link-status",
            vec![status.status.gateway_device_id.to_string().into_bytes()],
            false,
        ),
        PrivatePayload::RcsLinkEligibility(eligibility) => (
            b"rcs-link-eligibility",
            vec![
                eligibility
                    .eligibility
                    .gateway_device_id
                    .to_string()
                    .into_bytes(),
                eligibility
                    .eligibility
                    .conversation_id
                    .to_string()
                    .into_bytes(),
            ],
            false,
        ),
        PrivatePayload::ContactBookState { book } => {
            (b"contact-book", vec![text(book, "id")?], false)
        }
        PrivatePayload::ContactUpserted { book, contact } => {
            let book_id = text(book, "id").or_else(|_| text(contact, "book_id"))?;
            (b"contact", vec![book_id, text(contact, "id")?], false)
        }
        PrivatePayload::ContactRemoved {
            book_id,
            contact_id,
            ..
        } => (
            b"contact",
            vec![book_id.as_bytes().to_vec(), contact_id.as_bytes().to_vec()],
            true,
        ),
        // The book fence is the retained frontier of its book, so it is never terminal. It has its
        // own group: a later book state of the same book never supersedes it.
        PrivatePayload::ContactBookDeleted {
            book_id,
            owner_device_id,
            ..
        } => (
            b"contact-book-deleted",
            vec![
                book_id.as_bytes().to_vec(),
                owner_device_id.as_bytes().to_vec(),
            ],
            false,
        ),
        PrivatePayload::ContactBookDeletedMember {
            book_id,
            contact_id,
            ..
        } => (
            b"contact",
            vec![book_id.as_bytes().to_vec(), contact_id.as_bytes().to_vec()],
            true,
        ),
        // Requests are actionable for at most 7 days, far inside the 90-day terminal window, so
        // a request is a terminal root: an unanswered one expires instead of living forever.
        PrivatePayload::ContactEditRequest { request } => (
            b"contact-edit-request",
            vec![text(request, "request_id")?],
            true,
        ),
        // Final results end the lifecycle; intermediate ones (awaiting approval, outcome
        // unknown) stay non-terminal and are superseded by the next result for the request.
        PrivatePayload::ContactEditResult { result } => {
            let status = result
                .get("status")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let terminal = matches!(
                status,
                "applied" | "conflict" | "rejected" | "expired" | "failed"
            );
            (
                b"contact-edit-result",
                vec![text(result, "request_id")?],
                terminal,
            )
        }
        PrivatePayload::ContactScanRequest { request } => (
            b"contact-scan-request",
            vec![text(request, "request_id")?],
            true,
        ),
        PrivatePayload::ContactScanResult { result } => (
            b"contact-scan-result",
            vec![text(result, "request_id")?],
            matches!(
                result.get("state").and_then(serde_json::Value::as_str),
                Some("completed" | "blocked" | "failed" | "expired")
            ),
        ),
        PrivatePayload::MessageHistorySource { source } => (
            b"message-history-source",
            vec![text(source, "producer")?],
            false,
        ),
        PrivatePayload::MessageHistoryRequest { request } => (
            b"message-history-request",
            vec![text(request, "request_id")?],
            true,
        ),
        PrivatePayload::MessageHistoryResult { result } => (
            b"message-history-result",
            vec![text(result, "request_id")?],
            matches!(
                result.get("state").and_then(serde_json::Value::as_str),
                Some("completed" | "partial" | "blocked" | "failed" | "expired" | "cancelled")
            ),
        ),
        PrivatePayload::MessageHistoryCancel { cancel } => (
            b"message-history-cancel",
            vec![text(cancel, "request_id")?],
            true,
        ),
        _ => return Ok(None),
    }))
}

/// Frontier identity of a compactable payload: the set of records one new state supersedes.
/// Notification posts and removals of one key (all lifetimes) share an identity, as do an edit
/// request and all its results. Dismissals are standalone terminal roots.
pub(crate) fn compaction_identity(payload: &PrivatePayload) -> Option<String> {
    match payload {
        PrivatePayload::RcsMessageStatus { message_id, .. } => {
            Some(format!("rcs-message-status:{message_id}"))
        }
        PrivatePayload::RcsMessageReported { message_id, .. } => {
            Some(format!("rcs-message-reported:{message_id}"))
        }
        PrivatePayload::NotificationPosted { notification } => Some(format!(
            "notification:{}:{}",
            notification.target.source_device_id, notification.target.notification_key
        )),
        PrivatePayload::NotificationRemoved { target, .. } => Some(format!(
            "notification:{}:{}",
            target.source_device_id, target.notification_key
        )),
        PrivatePayload::NotificationDismissalStatus {
            source_device_id, ..
        } => Some(format!("notification-dismissal-status:{source_device_id}")),
        PrivatePayload::AppFilter { filter, .. } => Some(format!(
            "app-filter:{}:{}",
            filter.source_device_id, filter.package_name
        )),
        PrivatePayload::ConversationFolder {
            conversation_id, ..
        } => Some(format!("conversation-folder:{conversation_id}")),
        PrivatePayload::ConversationPin {
            conversation_id, ..
        } => Some(format!("conversation-pin:{conversation_id}")),
        PrivatePayload::ConversationNickname {
            conversation_id, ..
        } => Some(format!("conversation-nickname:{conversation_id}")),
        PrivatePayload::SenderBlocklist {
            writer_device_id, ..
        } => Some(format!("sender-blocklist:{writer_device_id}")),
        PrivatePayload::SenderUnblockRequest { request_id, .. }
        | PrivatePayload::SenderUnblockResult { request_id, .. } => {
            Some(format!("sender-unblock:{request_id}"))
        }
        PrivatePayload::ConversationTone { seed, .. } => Some(format!("conversation-tone:{seed}")),
        PrivatePayload::NetworkAccountState(state) => Some(format!(
            "network-account:{}:{}",
            state.network, state.account_id
        )),
        PrivatePayload::NetworkConversation(conversation) => Some(format!(
            "network-conversation:{}",
            conversation.conversation_id
        )),
        PrivatePayload::NetworkReactions(reactions) => {
            Some(format!("network-reactions:{}", reactions.message_id))
        }
        PrivatePayload::NetworkReadWatermark(watermark) => Some(format!(
            "network-read-watermark:{}",
            watermark.conversation_id
        )),
        PrivatePayload::RcsMediaState {
            message_id,
            attachment_index,
            ..
        } => Some(format!("rcs-media-state:{message_id}:{attachment_index}")),
        PrivatePayload::RcsMediaDemand {
            message_id,
            source_gateway_id,
            attachment_indexes,
        } => Some(format!(
            "rcs-media-demand:{message_id}:{source_gateway_id}:{}",
            rcs_media::index_key(attachment_indexes)
        )),
        PrivatePayload::NotificationPreferences { .. } => {
            Some(notification_preferences::IDENTITY.to_owned())
        }
        PrivatePayload::RcsConversationMetadata(metadata) => Some(format!(
            "rcs-conversation-metadata:{}",
            metadata.conversation_id
        )),
        PrivatePayload::ConversationGroupMetadata(metadata) => Some(format!(
            "conversation_group_metadata:{}",
            metadata.conversation_id
        )),
        PrivatePayload::RcsLinkStatus(status) => Some(format!(
            "rcs-link-status:{}",
            status.status.gateway_device_id
        )),
        PrivatePayload::RcsLinkEligibility(eligibility) => Some(format!(
            "rcs-link-eligibility:{}:{}",
            eligibility.eligibility.gateway_device_id, eligibility.eligibility.conversation_id
        )),
        PrivatePayload::ContactBookState { book } => book
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(|id| format!("contact-book:{id}")),
        PrivatePayload::ContactUpserted { book, contact } => book
            .get("id")
            .and_then(serde_json::Value::as_str)
            .or_else(|| contact.get("book_id").and_then(serde_json::Value::as_str))
            .zip(contact.get("id").and_then(serde_json::Value::as_str))
            .map(|(book, contact)| format!("contact:{book}:{contact}")),
        PrivatePayload::ContactRemoved {
            book_id,
            contact_id,
            ..
        } => Some(format!("contact:{book_id}:{contact_id}")),
        PrivatePayload::ContactBookDeleted {
            book_id,
            owner_device_id,
            ..
        } => Some(format!("contact-book-deleted:{book_id}:{owner_device_id}")),
        PrivatePayload::ContactBookDeletedMember {
            book_id,
            contact_id,
            ..
        } => Some(format!("contact:{book_id}:{contact_id}")),
        PrivatePayload::ContactEditRequest { request } => request
            .get("request_id")
            .and_then(serde_json::Value::as_str)
            .map(|id| format!("contact-edit:{id}")),
        PrivatePayload::ContactEditResult { result } => result
            .get("request_id")
            .and_then(serde_json::Value::as_str)
            .map(|id| format!("contact-edit:{id}")),
        PrivatePayload::ContactScanRequest { request } => request
            .get("request_id")
            .and_then(serde_json::Value::as_str)
            .map(|id| format!("contact-scan:{id}")),
        PrivatePayload::ContactScanResult { result } => result
            .get("request_id")
            .and_then(serde_json::Value::as_str)
            .map(|id| format!("contact-scan:{id}")),
        PrivatePayload::MessageHistorySource { source } => source
            .get("producer")
            .and_then(serde_json::Value::as_str)
            .map(|producer| format!("message-history-source:{producer}")),
        PrivatePayload::MessageHistoryRequest { request } => request
            .get("request_id")
            .and_then(serde_json::Value::as_str)
            .map(|id| format!("message-history-request:{id}")),
        PrivatePayload::MessageHistoryResult { result } => result
            .get("request_id")
            .and_then(serde_json::Value::as_str)
            .map(|id| format!("message-history-result:{id}")),
        PrivatePayload::MessageHistoryCancel { cancel } => cancel
            .get("request_id")
            .and_then(serde_json::Value::as_str)
            .map(|id| format!("message-history-cancel:{id}")),
        _ => None,
    }
}
