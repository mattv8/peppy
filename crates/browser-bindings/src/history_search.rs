use super::*;

fn window_conversation_id(request: &peppy_client_core::MessageWindowRequest) -> &str {
    use peppy_client_core::MessageWindowRequest;
    match request {
        MessageWindowRequest::Around {
            conversation_id, ..
        }
        | MessageWindowRequest::Older {
            conversation_id, ..
        }
        | MessageWindowRequest::Newer {
            conversation_id, ..
        }
        | MessageWindowRequest::Refresh {
            conversation_id, ..
        } => conversation_id,
    }
}

impl BrowserCore {
    pub(super) fn load_history(&self, args: Value) -> Result<Value, Failure> {
        let revoked = self.context.revoked_device_ids.clone();
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct HistoryRequest {
            conversation_id: String,
            before_message_id: String,
        }
        let request: HistoryRequest = serde_json::from_value(args).map_err(|_| invalid())?;
        let conversation =
            ConversationId::from_str(&request.conversation_id).map_err(|_| invalid())?;
        let before = MessageId::from_str(&request.before_message_id).map_err(|_| invalid())?;
        let client = self.client()?;
        if is_network_conversation(client, &request.conversation_id)? {
            let window = dto::networks::network_message_window(
                client,
                peppy_client_core::MessageWindowRequest::Older {
                    conversation_id: request.conversation_id.clone(),
                    message_id: before.to_string(),
                },
            )
            .map_err(core)?;
            return serde_json::to_value(dto::HistoryPage {
                conversation_id: request.conversation_id,
                messages: window.messages,
                has_more: window.has_older,
            })
            .map_err(|_| core(CoreError::Database));
        }
        let page = client
            .messages_page(conversation, Some(before), HISTORY_PAGE_SIZE)
            .map_err(core)?;
        let client = self.client()?;
        let replies = rcs_receive::page_replies(client, &page.messages)?;
        let messages = page
            .messages
            .iter()
            .map(|message| rcs_receive::message_view(client, message, &revoked, &replies))
            .collect::<Result<Vec<_>, _>>()?;
        serde_json::to_value(dto::HistoryPage {
            conversation_id: conversation.to_string(),
            messages,
            has_more: page.has_more,
        })
        .map_err(|_| core(CoreError::Database))
    }

    pub(super) fn search_local(&self, args: Value) -> Result<Value, Failure> {
        let input: dto::LocalSearchRequestView =
            serde_json::from_value(args).map_err(|_| invalid())?;
        let page = self.client()?.search_local(input.into()).map_err(core)?;
        serde_json::to_value(dto::local_search_page_view(page))
            .map_err(|_| core(CoreError::Database))
    }

    pub(super) fn advance_search_index(&self, args: Value) -> Result<Value, Failure> {
        let input: dto::AdvanceSearchIndexInputView =
            serde_json::from_value(args).map_err(|_| invalid())?;
        let progress = self
            .client()?
            .advance_search_index(input.budget_rows)
            .map_err(core)?;
        serde_json::to_value(dto::search_index_progress_view(progress))
            .map_err(|_| core(CoreError::Database))
    }

    pub(super) fn load_message_window(&self, args: Value) -> Result<Value, Failure> {
        let revoked = self.context.revoked_device_ids.clone();
        let input: dto::MessageWindowRequestView =
            serde_json::from_value(args).map_err(|_| invalid())?;
        let client = self.client()?;
        let request: peppy_client_core::MessageWindowRequest = input.into();
        if is_network_conversation(client, window_conversation_id(&request))? {
            return serde_json::to_value(
                dto::networks::network_message_window(client, request).map_err(core)?,
            )
            .map_err(|_| core(CoreError::Database));
        }
        let window = client.load_message_window(request).map_err(core)?;
        let replies = rcs_receive::page_replies(client, &window.messages)?;
        serde_json::to_value(dto::try_message_window_view(window, |message| {
            rcs_receive::message_view(client, &message, &revoked, &replies)
        })?)
        .map_err(|_| core(CoreError::Database))
    }

    pub(super) fn retry_rcs_media_download(&self, args: Value) -> Result<Value, Failure> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct RetryRcsMediaDownload {
            message_id: String,
            attachment_index: u32,
        }
        let request: RetryRcsMediaDownload = serde_json::from_value(args).map_err(|_| invalid())?;
        let message_id = MessageId::from_str(&request.message_id).map_err(|_| invalid())?;
        self.client()?
            .demand_rcs_media_retry_for_attachment(message_id, request.attachment_index)
            .map_err(core)?;
        Ok(json!({}))
    }
}

pub(super) fn load_carrier_history(
    client: &Client,
    conversation_id: ConversationId,
    history_from_message_id: Option<MessageId>,
    bounded_history: bool,
    revoked: &HashSet<String>,
) -> Result<(Vec<dto::MessageView>, bool), Failure> {
    let anchored = match history_from_message_id {
        Some(anchor) => match client.messages_page(conversation_id, Some(anchor), 1) {
            Ok(older_probe) => {
                let has_more = !older_probe.messages.is_empty();
                let messages = if bounded_history {
                    client.messages_since_bounded(
                        conversation_id,
                        anchor,
                        peppy_client_core::MAX_HISTORY_PAGE,
                    )
                } else {
                    client.messages_since(conversation_id, anchor).map(Some)
                };
                match messages {
                    Ok(messages) => messages.map(|messages| (messages, has_more)),
                    Err(CoreError::InvalidRequest("history anchor")) => None,
                    Err(err) => return Err(core(err)),
                }
            }
            Err(CoreError::InvalidRequest("history anchor")) => None,
            Err(err) => return Err(core(err)),
        },
        None => None,
    };
    let (history, has_more) = match anchored {
        Some(history) => history,
        None => {
            let page = client
                .messages_page(conversation_id, None, HISTORY_PAGE_SIZE)
                .map_err(core)?;
            (page.messages, page.has_more)
        }
    };
    let replies = rcs_receive::page_replies(client, &history)?;
    let messages = history
        .iter()
        .map(|message| rcs_receive::message_view(client, message, revoked, &replies))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((messages, has_more))
}
