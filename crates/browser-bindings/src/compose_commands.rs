use super::*;

impl BrowserCore {
    pub(super) fn save_draft(&self, args: Value) -> Result<Value, Failure> {
        let input: DraftInput = serde_json::from_value(args).map_err(|_| invalid())?;
        parse_revision(&input.expected_revision)?;
        let client = self.client()?;
        let draft = compose::save_draft(client, &input).map_err(compose_failure)?;
        let draft_id = draft.id.parse().map_err(|_| core(CoreError::Database))?;
        let saved = client
            .compose_draft(draft_id)
            .map_err(core)?
            .ok_or_else(|| core(CoreError::Database))?;
        serde_json::to_value(
            Self::draft_view_with_browser_attachments(client, &saved).map_err(core)?,
        )
        .map_err(|_| core(CoreError::Database))
    }

    pub(super) fn send_draft(&self, args: Value) -> Result<Value, Failure> {
        let input: DraftInput = serde_json::from_value(args).map_err(|_| invalid())?;
        parse_revision(&input.expected_revision)?;
        let client = self.client()?;
        if is_network_conversation(client, &input.conversation_id)? {
            return Err(Failure::new(
                "network-read-only",
                "Network conversations are read-only in the browser.",
            ));
        }
        let gateways = self
            .gateways_known
            .then(|| self.context.gateways.as_deref().unwrap_or(&[]));
        serde_json::to_value(
            compose::send_draft(client, &input, gateways).map_err(compose_failure)?,
        )
        .map_err(|_| core(CoreError::Database))
    }

    /// Explicit "Send again" of a message whose send may not have reached the carrier. The
    /// revoked set and the phone list come from the verified server roster only.
    pub(super) fn send_again(&self, args: Value) -> Result<Value, Failure> {
        let input: compose::SendAgainInput = serde_json::from_value(args).map_err(|_| invalid())?;
        let gateways = self
            .gateways_known
            .then(|| self.context.gateways.as_deref().unwrap_or(&[]));
        serde_json::to_value(
            compose::send_again(
                self.client()?,
                &input,
                gateways,
                &self.context.revoked_device_ids,
            )
            .map_err(compose_failure)?,
        )
        .map_err(|_| core(CoreError::Database))
    }

    pub(super) fn discard_draft(&self, args: Value) -> Result<Value, Failure> {
        let input: DiscardDraftInput = serde_json::from_value(args).map_err(|_| invalid())?;
        parse_revision(&input.expected_revision)?;
        compose::discard_draft(self.client()?, &input).map_err(compose_failure)?;
        Ok(json!({}))
    }

    pub(super) fn mark_seen(&self, args: Value) -> Result<Value, Failure> {
        let ids = args
            .get("visibleMessageIds")
            .and_then(Value::as_array)
            .ok_or_else(invalid)?;
        if ids.len() > peppy_client_core::MAX_SEEN_BATCH_SIZE {
            return Err(invalid());
        }
        let ids = ids
            .iter()
            .map(|id| MessageId::from_str(id.as_str().ok_or_else(invalid)?).map_err(|_| invalid()))
            .collect::<Result<Vec<_>, _>>()?;
        let client = self.client()?;
        if let Some((thread, newest)) = network_read_batch(client, &ids)? {
            client
                .set_network_read_watermark(thread, newest)
                .map_err(core)?;
        } else {
            client.mark_seen_batch(&ids).map_err(core)?;
        }
        Ok(json!({}))
    }

    pub(super) fn unread_message_batches(&self, args: Value) -> Result<Value, Failure> {
        no_args(args)?;
        let client = self.client()?;
        let mut batches = client.unread_message_batches().map_err(core)?;
        let unread: Vec<_> = client
            .network_conversations()
            .map_err(core)?
            .into_iter()
            .filter(|row| row.unread_count > 0)
            .map(|row| row.conversation_id)
            .collect();
        for chunk in unread.chunks(500) {
            let inbox: Vec<_> = client
                .conversation_pin_states(chunk)
                .map_err(core)?
                .into_iter()
                .filter_map(|(id, _, folder)| {
                    (folder == peppy_client_core::ConversationFolder::Inbox).then_some(id)
                })
                .collect();
            let newest = client.network_latest_message_keys(&inbox).map_err(core)?;
            batches.extend(
                inbox
                    .iter()
                    .filter_map(|id| newest.get(id).map(|(_, message)| vec![*message])),
            );
        }
        let batches: Vec<Vec<String>> = batches
            .into_iter()
            .map(|batch| batch.into_iter().map(|id| id.to_string()).collect())
            .collect();
        Ok(json!(batches))
    }

    pub(super) fn mark_read_batch(&self, args: Value) -> Result<Value, Failure> {
        let ids = message_ids(args)?;
        let client = self.client()?;
        // The bounded core batch rejects oversized input before looking up any message IDs.
        let count = if ids.len() <= peppy_client_core::READ_STATE_BATCH_SIZE
            && let Some((thread, newest)) = network_read_batch(client, &ids)?
        {
            u64::from(
                client
                    .set_network_read_watermark(thread, newest)
                    .map_err(core)?,
            )
        } else {
            client.mark_read_batch(&ids).map_err(core)?
        };
        Ok(json!(count.to_string()))
    }
}

fn network_read_batch(
    client: &Client,
    ids: &[MessageId],
) -> Result<Option<(ConversationId, MessageId)>, Failure> {
    let mut thread = None;
    let mut non_network = false;
    for id in ids {
        match client.network_message_conversation(*id).map_err(core)? {
            Some(id) if thread.is_some_and(|existing| existing != id) => return Err(invalid()),
            Some(id) => thread = Some(id),
            None => non_network = true,
        }
    }
    let Some(thread) = thread else {
        return Ok(None);
    };
    if non_network {
        return Err(invalid());
    }
    let unique: std::collections::HashSet<_> = ids.iter().copied().collect();
    let mut newest: Option<(i64, String, MessageId)> = None;
    let unique: Vec<_> = unique.into_iter().collect();
    for chunk in unique.chunks(peppy_client_core::HISTORY_REFRESH_LIMIT) {
        let window = client
            .load_message_window(peppy_client_core::MessageWindowRequest::Refresh {
                conversation_id: thread.to_string(),
                message_ids: chunk.iter().map(ToString::to_string).collect(),
            })
            .map_err(core)?;
        if window.network_messages.len() != chunk.len() {
            return Err(invalid());
        }
        for row in window.network_messages {
            let key = (row.sent_at_ms, row.message_id.to_string(), row.message_id);
            if newest
                .as_ref()
                .is_none_or(|old| (&key.0, &key.1) > (&old.0, &old.1))
            {
                newest = Some(key);
            }
        }
    }
    Ok(Some((thread, newest.ok_or_else(invalid)?.2)))
}

fn message_ids(args: Value) -> Result<Vec<MessageId>, Failure> {
    args.get("messageIds")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?
        .iter()
        .map(|id| MessageId::from_str(id.as_str().ok_or_else(invalid)?).map_err(|_| invalid()))
        .collect()
}

pub(super) fn compose_failure(error: ComposeError) -> Failure {
    match error {
        ComposeError::Ui { code, message } => Failure::new(code, message),
        ComposeError::Core(CoreError::InvalidRequest(_)) => invalid(),
        ComposeError::Core(error) => core(error),
        ComposeError::AfterRoute {
            source,
            current_revision,
        } => {
            let mut failure = core(source);
            failure.current_revision = Some(current_revision.to_string());
            failure
        }
    }
}
