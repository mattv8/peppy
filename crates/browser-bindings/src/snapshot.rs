use super::*;
use crate::history_search::load_carrier_history;

struct SingleConversationResolution {
    active_id: ConversationId,
    view: dto::ConversationView,
    draft: Option<peppy_client_core::ComposeDraft>,
    is_existing: bool,
    redirect: Option<dto::RequestedRedirect>,
}

impl BrowserCore {
    pub(super) fn member_change_gateway_available(
        &self,
        conversation: ConversationId,
    ) -> Result<bool, Failure> {
        let owner = self
            .client()?
            .group_member_change_owner(conversation)
            .map_err(core)?;
        Ok(self.context.rcs_roster_validated
            && owner.is_some_and(|owner| self.context.verified_gateways.contains(&owner)))
    }

    /// Whether the live RCS group's name-change gateway is online: `None` when no gateway owns
    /// the group, otherwise the same presence rule as `member_change_gateway_available`.
    pub(super) fn name_change_gateway_available(
        &self,
        conversation: ConversationId,
    ) -> Result<Option<bool>, Failure> {
        let owner = self
            .client()?
            .group_name_change_owner(conversation)
            .map_err(core)?;
        Ok(owner.map(|owner| {
            self.server_connected()
                && self.context.rcs_roster_validated
                && self.context.verified_online_gateways.contains(&owner)
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn project_carrier_conversation_view(
        &self,
        client: &Client,
        row: peppy_client_core::ConversationProjectionRow,
        draft: Option<(&peppy_client_core::ComposeDraft, bool)>,
        load_messages: bool,
        history_from_message_id: Option<MessageId>,
        bounded_history: bool,
        revoked: &HashSet<String>,
    ) -> Result<dto::ConversationView, Failure> {
        let reaction_gateways = self.context.gateways.as_deref().unwrap_or_default();
        let conversation = &row.summary;
        let draft_ref = draft.map(|(draft, _)| draft);
        let compose_intent = draft.is_some_and(|(_, is_new)| is_new);
        let reactions = peppy_desktop_api::reactions::conversation_reactions(
            conversation,
            reaction_gateways,
            draft_ref.and_then(|draft| draft.route.as_ref()),
        );
        let draft_only = compose_intent && row.latest.is_none();
        let name = row
            .latest
            .as_ref()
            .map(latest_counterpart)
            .or_else(|| draft_ref.map(|draft| draft.recipients.join(", ")))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Conversation".into());
        let preview = row
            .latest
            .as_ref()
            .map(|message| {
                if message.body.is_empty() && message.has_attachments {
                    "Attachment".into()
                } else {
                    message.body.clone()
                }
            })
            .unwrap_or_default();
        let (messages, has_older_messages) = if load_messages {
            let (messages, has_more) = load_carrier_history(
                client,
                conversation.conversation_id,
                history_from_message_id,
                bounded_history,
                revoked,
            )?;
            (messages, Some(has_more))
        } else {
            (Vec::new(), None)
        };
        let mut group =
            dto::conversation_group_view(client, conversation.conversation_id).map_err(core)?;
        if let Some(group) = &mut group {
            group.can_change_members = group.can_change_members
                && self.member_change_gateway_available(conversation.conversation_id)?;
            let owner_online = self.name_change_gateway_available(conversation.conversation_id)?;
            dto::group::apply_group_name_change_host_state(group, false, owner_online);
        }
        Ok(dto::ConversationView {
            source: None,
            id: conversation.conversation_id.to_string(),
            name,
            nickname: conversation.nickname.clone(),
            preview,
            unread: conversation.unread_count,
            messages,
            has_older_messages,
            participants: row.mms_recipients,
            recipientless_draft: false,
            draft_only,
            compose_intent,
            pinned: conversation.pinned,
            folder: conversation.folder,
            folder_reason: conversation.folder_reason,
            unblock: conversation.unblock,
            can_unblock: conversation.can_unblock,
            rcs_encryption: row
                .rcs_metadata
                .as_ref()
                .and_then(|item| item.rcs_encryption),
            rcs_history_gap: row
                .rcs_metadata
                .as_ref()
                .is_some_and(|item| item.rcs_history_gap),
            group,
            reaction_support: Some(reactions.support),
            reaction_gateway_id: reactions.gateway_id,
        })
    }

    fn resolve_single_conversation(
        &self,
        client: &Client,
        requested_id: ConversationId,
        metadata_only: bool,
        history_from_message_id: Option<MessageId>,
        revoked: &HashSet<String>,
    ) -> Result<SingleConversationResolution, Failure> {
        if let Some(row) = client
            .single_conversation_projection(requested_id)
            .map_err(core)?
        {
            let draft_entry = client
                .compose_draft_for_conversation(requested_id)
                .map_err(core)?;
            let view = self.project_carrier_conversation_view(
                client,
                row,
                draft_entry.as_ref().map(|(draft, is_new)| (draft, *is_new)),
                !metadata_only,
                history_from_message_id,
                true,
                revoked,
            )?;
            return Ok(SingleConversationResolution {
                active_id: requested_id,
                view,
                draft: draft_entry.map(|(draft, _)| draft),
                is_existing: true,
                redirect: None,
            });
        }
        if let Some(mut view) =
            dto::networks::network_conversation(client, requested_id).map_err(core)?
        {
            apply_network_nicknames(client, std::slice::from_mut(&mut view))?;
            if !metadata_only {
                populate_active_network_messages(client, requested_id, &mut view)?;
            }
            let draft = client
                .compose_draft_for_conversation(requested_id)
                .map_err(core)?
                .map(|(draft, _)| draft);
            return Ok(SingleConversationResolution {
                active_id: requested_id,
                view,
                draft,
                is_existing: false,
                redirect: None,
            });
        }
        if let Some(target_id) = client.conversation_redirect(requested_id).map_err(core)? {
            let redirect = || {
                Some(dto::RequestedRedirect {
                    from: requested_id.to_string(),
                    to: target_id.to_string(),
                })
            };
            if let Some(row) = client
                .single_conversation_projection(target_id)
                .map_err(core)?
            {
                let draft_entry = client
                    .compose_draft_for_conversation(target_id)
                    .map_err(core)?;
                let view = self.project_carrier_conversation_view(
                    client,
                    row,
                    draft_entry.as_ref().map(|(draft, is_new)| (draft, *is_new)),
                    !metadata_only,
                    history_from_message_id,
                    true,
                    revoked,
                )?;
                return Ok(SingleConversationResolution {
                    active_id: target_id,
                    view,
                    draft: draft_entry.map(|(draft, _)| draft),
                    is_existing: true,
                    redirect: redirect(),
                });
            }
            if let Some(mut view) =
                dto::networks::network_conversation(client, target_id).map_err(core)?
            {
                apply_network_nicknames(client, std::slice::from_mut(&mut view))?;
                if !metadata_only {
                    populate_active_network_messages(client, target_id, &mut view)?;
                }
                let draft = client
                    .compose_draft_for_conversation(target_id)
                    .map_err(core)?
                    .map(|(draft, _)| draft);
                return Ok(SingleConversationResolution {
                    active_id: target_id,
                    view,
                    draft,
                    is_existing: false,
                    redirect: redirect(),
                });
            }
            if let Some((draft, _)) = client
                .compose_draft_for_conversation(target_id)
                .map_err(core)?
            {
                let view = draft_only_conversation_view(&draft);
                return Ok(SingleConversationResolution {
                    active_id: target_id,
                    view,
                    draft: Some(draft),
                    is_existing: false,
                    redirect: redirect(),
                });
            }
        }
        if let Some((draft, _)) = client
            .compose_draft_for_conversation(requested_id)
            .map_err(core)?
        {
            let view = draft_only_conversation_view(&draft);
            return Ok(SingleConversationResolution {
                active_id: requested_id,
                view,
                draft: Some(draft),
                is_existing: false,
                redirect: None,
            });
        }
        Err(core(CoreError::NotFound))
    }

    pub(super) fn snapshot(&self, args: Value) -> Result<Value, Failure> {
        let revoked = self.context.revoked_device_ids.clone();
        let metadata_only = match args.get("metadataOnly") {
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(invalid()),
            None => false,
        };
        let conversation_only = match args.get("conversationOnly") {
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(invalid()),
            None => false,
        };
        let client = self.client()?;
        let (views, active, active_is_existing, requested_redirect, active_draft_view) =
            if conversation_only {
                let requested_id = args
                    .get("conversationId")
                    .and_then(Value::as_str)
                    .and_then(|id| ConversationId::from_str(id).ok())
                    .ok_or_else(invalid)?;
                let history_from_message_id = match args.get("historyFromMessageId") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(id)) => {
                        Some(MessageId::from_str(id).map_err(|_| invalid())?)
                    }
                    Some(_) => return Err(invalid()),
                };
                let resolved = self.resolve_single_conversation(
                    client,
                    requested_id,
                    metadata_only,
                    history_from_message_id,
                    &revoked,
                )?;
                let draft_view = resolved
                    .draft
                    .as_ref()
                    .map(|draft| Self::draft_view_with_browser_attachments(client, draft))
                    .transpose()
                    .map_err(core)?;
                (
                    vec![resolved.view],
                    Some(resolved.active_id),
                    resolved.is_existing,
                    resolved.redirect,
                    draft_view,
                )
            } else {
                let explicitly_requested = args.get("conversationId").is_some();
                let requested = args
                    .get("conversationId")
                    .and_then(Value::as_str)
                    .and_then(|id| ConversationId::from_str(id).ok());
                let projections = client.list_conversation_projections().map_err(core)?;
                let drafts = client.compose_drafts().map_err(core)?;
                let new_draft_ids = client.new_compose_draft_ids().map_err(core)?;
                let drafts_by_conversation: HashMap<ConversationId, _> = drafts
                    .iter()
                    .map(|draft| (draft.conversation_id, draft))
                    .collect();
                let conversation_ids: HashSet<_> = projections
                    .iter()
                    .map(|row| row.summary.conversation_id)
                    .collect();
                let mut network_views =
                    dto::networks::network_conversations(client).map_err(core)?;
                apply_network_nicknames(client, &mut network_views)?;
                let network_ids: HashSet<_> = network_views
                    .iter()
                    .filter_map(|view| ConversationId::from_str(&view.id).ok())
                    .collect();
                let redirect_target = match requested {
                    Some(id) if !conversation_ids.contains(&id) && !network_ids.contains(&id) => {
                        client.conversation_redirect(id).map_err(core)?
                    }
                    _ => None,
                };
                let redirected = redirect_target.filter(|id| {
                    conversation_ids.contains(id)
                        || network_ids.contains(id)
                        || drafts_by_conversation.contains_key(id)
                });
                let requested_redirect =
                    requested
                        .zip(redirected)
                        .map(|(from, to)| dto::RequestedRedirect {
                            from: from.to_string(),
                            to: to.to_string(),
                        });
                let requested = redirected.or_else(|| {
                    requested.filter(|id| {
                        conversation_ids.contains(id)
                            || network_ids.contains(id)
                            || drafts_by_conversation.contains_key(id)
                    })
                });
                let history_from_message_id = if requested.is_some() {
                    args.get("historyFromMessageId")
                        .and_then(Value::as_str)
                        .map(|id| MessageId::from_str(id).map_err(|_| invalid()))
                        .transpose()?
                } else {
                    None
                };
                let active = if redirect_target.is_some() && redirected.is_none() {
                    requested
                } else {
                    requested
                        .or_else(|| projections.first().map(|row| row.summary.conversation_id))
                        .or_else(|| drafts.first().map(|draft| draft.conversation_id))
                };
                let mut views =
                    Vec::with_capacity(projections.len() + network_views.len() + drafts.len());
                for row in projections {
                    let conversation_id = row.summary.conversation_id;
                    let draft = drafts_by_conversation
                        .get(&conversation_id)
                        .copied()
                        .map(|draft| (draft, new_draft_ids.contains(&draft.draft_id)));
                    let load_messages = !metadata_only && Some(conversation_id) == active;
                    views.push(self.project_carrier_conversation_view(
                        client,
                        row,
                        draft,
                        load_messages,
                        history_from_message_id,
                        false,
                        &revoked,
                    )?);
                }
                // Network conversations are read-only here: rows carry `source`, the active one carries its
                // newest page, and nothing is sent from them (see `send_draft`).
                for mut view in network_views {
                    let conversation_id = ConversationId::from_str(&view.id)
                        .map_err(|_| core(CoreError::Database))?;
                    if !metadata_only && Some(conversation_id) == active {
                        populate_active_network_messages(client, conversation_id, &mut view)?;
                    }
                    views.push(view);
                }
                for draft in drafts
                    .iter()
                    .filter(|draft| !conversation_ids.contains(&draft.conversation_id))
                {
                    views.push(draft_only_conversation_view(draft));
                }
                let active_is_existing = active.is_some_and(|id| conversation_ids.contains(&id))
                    && (!explicitly_requested || requested.is_some());
                let draft_view = active
                    .and_then(|id| drafts_by_conversation.get(&id).copied())
                    .map(|draft| Self::draft_view_with_browser_attachments(client, draft))
                    .transpose()
                    .map_err(core)?;
                (
                    views,
                    active,
                    active_is_existing,
                    requested_redirect,
                    draft_view,
                )
            };
        let keys = client.key_status().map_err(core)?;
        let unlocked = keys
            .active_epoch
            .is_some_and(|epoch| keys.unlocked_epochs.contains(&epoch));
        let (notifications, app_filters, notification_dismissal_blocks) = if conversation_only {
            (Vec::new(), Vec::new(), Vec::new())
        } else {
            let notices = client.notification_snapshot().map_err(core)?;
            (
                notices.notifications,
                notices.app_filters,
                notices
                    .dismissal_blocks
                    .into_iter()
                    .map(dto::NotificationDismissalBlock::from)
                    .collect(),
            )
        };
        let replay_progress = client.replay_progress().map_err(core)?;
        let (connection_state, connection_error_code) = connection_snapshot(&self.context);
        let rcs_status = dto::rcs_status::snapshot_at(
            client,
            self.context.gateways.as_deref().unwrap_or_default(),
            &self.context.revoked_device_ids,
            dto::rcs_status::SnapshotAccess {
                active_conversation: active,
                active_is_existing,
                roster_validated: self.context.rcs_roster_validated,
                unlocked,
                now_ms: now_ms(),
            },
        )
        .map_err(core)?;
        serde_json::to_value(dto::Snapshot {
            version: "1",
            mode: "browser",
            session_scope_id: None,
            connection: dto::Connection {
                state: connection_state,
                origin: self.context.origin.clone(),
                error_code: connection_error_code,
            },
            encryption: dto::Encryption {
                state: if unlocked { "unlocked" } else { "locked" },
                profile_fingerprint: None,
            },
            gateways: self.context.gateways.clone().unwrap_or_default(),
            conversations: views,
            notifications,
            app_filters,
            notification_dismissal_blocks,
            notification_preferences: client
                .notification_preferences()
                .map_err(core)?
                .unwrap_or_default(),
            active_conversation_id: active.map(|id| id.to_string()),
            requested_redirect,
            draft: active_draft_view,
            head: dto::Head {
                enabled: false,
                capability: "unsupported",
                note: Some("Browser window controls are unavailable.".into()),
                pinned_conversation_ids: None,
                panel: None,
            },
            desktop: Some(dto::Desktop {
                tray_available: false,
                start_at_login: false,
                startup_supported: false,
                background: false,
            }),
            device_role: self.context.device_role.clone(),
            pending_count: client.pending_outbox_count().map_err(core)? as u64,
            quarantine_count: client.quarantine_count().map_err(core)? as u64,
            contact_resolution: None,
            contact_name_conflicts: None,
            contact_books: None,
            contacts_pending_count: None,
            contact_sync: None,
            tone_overrides: unlocked
                .then(|| client.conversation_tones().map_err(core))
                .transpose()?,
            sync_progress: Some(dto::SyncProgress {
                phase: if replay_progress.waiting_for_keys > 0 {
                    dto::SyncProgressPhase::WaitingForKeys
                } else {
                    dto::SyncProgressPhase::Current
                },
                received_through: replay_progress.received_through.0.to_string(),
                processed_through: replay_progress.processed_through.0.to_string(),
                target_high_water: None,
                snapshot_received: None,
                snapshot_expected: None,
                snapshot_remaining: None,
                snapshot_total: None,
                update_completed: None,
                update_total: None,
            }),
            rcs_status,
            writes_paused: false,
            owner_promotion_supported: Some(self.context.owner_promotion_supported),
        })
        .map_err(|_| core(CoreError::Database))
    }

    pub(crate) fn draft_view_with_browser_attachments(
        client: &Client,
        draft: &peppy_client_core::ComposeDraft,
    ) -> Result<dto::DraftView, CoreError> {
        let mut view = dto::draft_view_with_sync(client, draft)?;
        let states: HashMap<_, _> = client
            .draft_attachment_states(draft.draft_id)?
            .into_iter()
            .collect();
        let mut attachment_ids = draft.attachment_ids.clone();
        if let Some(sync) = &view.sync {
            for conflict in &sync.conflicts {
                for id in &conflict.attachment_ids {
                    let id = id.parse().map_err(|_| CoreError::Database)?;
                    if !attachment_ids.contains(&id) {
                        attachment_ids.push(id);
                    }
                }
            }
        }
        view.attachments = Some(
            attachment_ids
                .into_iter()
                .map(|id| {
                    let draft_state = states.get(&id).copied();
                    match client.attachment_info(id) {
                        Ok(info) => {
                            let mut attachment = dto::attachment_view(&info, None, None);
                            attachment.draft_state =
                                draft_state.map(|draft_state| match draft_state {
                                    peppy_client_core::DraftAttachmentState::Saving => {
                                        dto::DraftAttachmentState::Saving
                                    }
                                    peppy_client_core::DraftAttachmentState::Local => {
                                        dto::DraftAttachmentState::Local
                                    }
                                    peppy_client_core::DraftAttachmentState::Waiting => {
                                        dto::DraftAttachmentState::Waiting
                                    }
                                    peppy_client_core::DraftAttachmentState::Uploading => {
                                        dto::DraftAttachmentState::Uploading
                                    }
                                    peppy_client_core::DraftAttachmentState::Uploaded => {
                                        dto::DraftAttachmentState::Uploaded
                                    }
                                    peppy_client_core::DraftAttachmentState::UploadFailed => {
                                        dto::DraftAttachmentState::UploadFailed
                                    }
                                    peppy_client_core::DraftAttachmentState::Downloading => {
                                        dto::DraftAttachmentState::Downloading
                                    }
                                    peppy_client_core::DraftAttachmentState::DownloadFailed => {
                                        dto::DraftAttachmentState::DownloadFailed
                                    }
                                    peppy_client_core::DraftAttachmentState::Unavailable => {
                                        dto::DraftAttachmentState::Unavailable
                                    }
                                });
                            attachment
                        }
                        Err(_)
                            if matches!(
                                draft_state,
                                Some(peppy_client_core::DraftAttachmentState::Saving)
                            ) =>
                        {
                            dto::AttachmentView {
                                id: id.to_string(),
                                name: "Saving image".into(),
                                media_type: "application/octet-stream".into(),
                                byte_size: 0,
                                state: dto::AttachmentStateDto::Uploading,
                                error: None,
                                preview_url: None,
                                transfer: None,
                                retryable: None,
                                media_hold: None,
                                media_meta: None,
                                remote_state: None,
                                local_available: Some(false),
                                draft_state: Some(dto::DraftAttachmentState::Saving),
                                index: None,
                                rcs_state: None,
                                rcs_send_status: None,
                            }
                        }
                        Err(_) => dto::AttachmentView {
                            id: id.to_string(),
                            name: "Image unavailable".into(),
                            media_type: "application/octet-stream".into(),
                            byte_size: 0,
                            state: dto::AttachmentStateDto::Failed,
                            error: None,
                            preview_url: None,
                            transfer: None,
                            retryable: Some(false),
                            media_hold: None,
                            media_meta: None,
                            remote_state: None,
                            local_available: Some(false),
                            draft_state: Some(dto::DraftAttachmentState::Unavailable),
                            index: None,
                            rcs_state: None,
                            rcs_send_status: None,
                        },
                    }
                })
                .collect(),
        );
        Ok(view)
    }
}

fn latest_counterpart(latest: &peppy_client_core::LatestMessageSummary) -> String {
    match latest.direction {
        peppy_client_core::Direction::Incoming => latest
            .sender_address
            .clone()
            .unwrap_or_else(|| "Unknown sender".into()),
        peppy_client_core::Direction::Outgoing if latest.recipients.is_empty() => {
            "Unknown recipient".into()
        }
        peppy_client_core::Direction::Outgoing => latest.recipients.join(", "),
    }
}

fn draft_only_conversation_view(draft: &peppy_client_core::ComposeDraft) -> dto::ConversationView {
    dto::ConversationView {
        source: None,
        id: draft.conversation_id.to_string(),
        name: if draft.recipients.is_empty() {
            "New message".into()
        } else {
            draft.recipients.join(", ")
        },
        nickname: None,
        preview: if draft.text.is_empty() {
            "Draft".into()
        } else {
            format!("Draft: {}", draft.text.chars().take(80).collect::<String>())
        },
        unread: 0,
        messages: Vec::new(),
        has_older_messages: None,
        participants: None,
        // Old recipientless compose rows predate the persisted intent bit. A row that
        // has no history is still a draft-only row for presentation purposes.
        recipientless_draft: draft.recipients.is_empty(),
        draft_only: true,
        compose_intent: true,
        pinned: false,
        folder: ConversationFolder::Inbox,
        folder_reason: None,
        unblock: None,
        can_unblock: false,
        rcs_encryption: None,
        rcs_history_gap: false,
        group: None,
        reaction_support: None,
        reaction_gateway_id: None,
    }
}

/// Fills each network view's personal nickname from one batched lookup.
fn apply_network_nicknames(
    client: &Client,
    views: &mut [dto::ConversationView],
) -> Result<(), Failure> {
    let ids: Vec<(usize, ConversationId)> = views
        .iter()
        .enumerate()
        .filter_map(|(index, view)| {
            ConversationId::from_str(&view.id)
                .ok()
                .map(|id| (index, id))
        })
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    // Client batches are capped at 500 ids; chunk so a long network list never fails whole.
    const NICKNAME_BATCH: usize = 500;
    for batch in ids.chunks(NICKNAME_BATCH) {
        let conversation_ids: Vec<ConversationId> = batch.iter().map(|(_, id)| *id).collect();
        let nicknames: HashMap<ConversationId, Option<String>> = client
            .conversation_nicknames(&conversation_ids)
            .map_err(core)?
            .into_iter()
            .collect();
        for (index, id) in batch {
            views[*index].nickname = nicknames.get(id).cloned().flatten();
        }
    }
    Ok(())
}

fn populate_active_network_messages(
    client: &Client,
    conversation_id: ConversationId,
    view: &mut dto::ConversationView,
) -> Result<(), Failure> {
    let page_size = u32::try_from(HISTORY_PAGE_SIZE + 1).map_err(|_| core(CoreError::Database))?;
    let mut page =
        dto::networks::network_message_page(client, &conversation_id.to_string(), None, page_size)
            .map_err(core)?;
    let has_more = page.len() > HISTORY_PAGE_SIZE;
    page.truncate(HISTORY_PAGE_SIZE);
    page.reverse();
    view.messages = page;
    view.has_older_messages = Some(has_more);
    Ok(())
}
