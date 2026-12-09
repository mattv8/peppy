use crate::{
    Client, ComposeDraft, ComposeDraftUpdate, ConversationId, DraftId, Error,
    conversation_for_compose_recipients, is_draft_only, json, load_compose_draft, params,
    require_address, require_body, require_subscription, to_i64,
};
use rusqlite::TransactionBehavior;

impl Client {
    /// Opens the recipient rail's intent on an established conversation.
    pub fn begin_compose_intent(
        &self,
        conversation_id: ConversationId,
        recipients: Vec<String>,
    ) -> Result<ComposeDraft, Error> {
        if recipients.is_empty() || recipients.len() > crate::MAX_DRAFT_RECIPIENTS {
            return Err(Error::InvalidRequest("draft requires 1 to 20 recipients"));
        }
        recipients
            .iter()
            .try_for_each(|address| require_address(address))?;
        let mut store = self.lock()?;
        let draft_key = store.active_epoch.and_then(|epoch| {
            store
                .keys
                .get(&epoch)
                .and_then(|keys| keys.draft.clone())
                .map(|key| (epoch, key))
        });
        let vault_id = store.config.vault_id;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !has_messages(&tx, conversation_id, None)? {
            return Err(Error::InvalidRequest("conversation has no messages"));
        }
        let existing = load_compose_draft(&tx, "conversation_id", &conversation_id.to_string())?;
        let (previous, mut draft) = if let Some(existing) = existing {
            let draft = establish_addressed_intent(&tx, existing.clone(), recipients)?;
            if draft.revision == existing.revision {
                return Ok(draft);
            }
            (existing, draft)
        } else {
            let draft = insert_initial_draft(
                &tx,
                conversation_id,
                ComposeDraftUpdate {
                    recipients,
                    ..Default::default()
                },
            )?;
            (blank_draft(&draft), draft)
        };
        if let Some((epoch, key)) = draft_key {
            draft =
                crate::draft_sync::record_local_save(&tx, &previous, draft, vault_id, epoch, &key)?;
        }
        tx.commit()?;
        Ok(draft)
    }

    /// Ends the intent, optionally returning a history-less draft to its origin.
    pub fn end_compose_intent(
        &self,
        draft_id: DraftId,
        expected_revision: u64,
        return_to: Option<ConversationId>,
    ) -> Result<ComposeDraft, Error> {
        let mut store = self.lock()?;
        let draft_key = store.active_epoch.and_then(|epoch| {
            store
                .keys
                .get(&epoch)
                .and_then(|keys| keys.draft.clone())
                .map(|key| (epoch, key))
        });
        let vault_id = store.config.vault_id;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(current) = load_compose_draft(&tx, "draft_id", &draft_id.to_string())? else {
            return Err(crate::unavailable_draft_error(&tx, draft_id)?);
        };
        if current.revision != expected_revision {
            return Err(Error::StaleDraft {
                current_revision: current.revision,
            });
        }
        let source_has_messages = has_messages(&tx, current.conversation_id, None)?;
        let (previous, mut draft) = if let Some(origin) = return_to {
            if source_has_messages || !has_messages(&tx, origin, Some(current.conversation_id))? {
                return Err(Error::InvalidRequest("invalid return conversation"));
            }
            let update = ComposeDraftUpdate {
                text: current.text.clone(),
                recipients: Vec::new(),
                attachment_ids: current.attachment_ids.clone(),
                route: current.route.clone(),
                group_name: None,
            };
            let (draft, previous) = crate::move_compose_draft(&tx, current, update, origin, false)?;
            crate::draft_sync::queue_discard_if_synced(&tx, draft_id)?;
            (previous, draft)
        } else {
            if !source_has_messages {
                return Err(Error::InvalidRequest("conversation has no messages"));
            }
            if !is_draft_only(&tx, draft_id)? {
                return Ok(current);
            }
            tx.execute(
                "UPDATE compose_drafts SET draft_only=0 WHERE draft_id=?",
                params![draft_id.to_string()],
            )?;
            tx.commit()?;
            return Ok(current);
        };
        if let Some((epoch, key)) = draft_key {
            draft =
                crate::draft_sync::record_local_save(&tx, &previous, draft, vault_id, epoch, &key)?;
        }
        tx.commit()?;
        Ok(draft)
    }

    /// Atomically opens or saves an initial compose draft without exposing a temporary blank row.
    pub fn save_new_compose_draft(
        &self,
        update: ComposeDraftUpdate,
    ) -> Result<ComposeDraft, Error> {
        require_body(&update.text, true)?;
        if update.recipients.len() > crate::MAX_DRAFT_RECIPIENTS {
            return Err(Error::InvalidRequest("draft allows at most 20 recipients"));
        }
        if update.attachment_ids.len() > crate::MAX_DRAFT_ATTACHMENTS {
            return Err(Error::InvalidRequest("draft allows at most 10 attachments"));
        }
        update
            .recipients
            .iter()
            .try_for_each(|address| require_address(address))?;
        if let Some(route) = &update.route {
            require_subscription(route)?;
        }

        let mut store = self.lock()?;
        let draft_key = store.active_epoch.and_then(|epoch| {
            store
                .keys
                .get(&epoch)
                .and_then(|keys| keys.draft.clone())
                .map(|key| (epoch, key))
        });
        let vault_id = store.config.vault_id;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (previous, mut draft) = if update.recipients.is_empty() {
            save_recipientless_draft(&tx, update)?
        } else {
            save_addressed_draft(&tx, update)?
        };
        if let Some((epoch, key)) = draft_key {
            draft =
                crate::draft_sync::record_local_save(&tx, &previous, draft, vault_id, epoch, &key)?;
        }
        tx.commit()?;
        Ok(draft)
    }
}

fn has_messages(
    conn: &rusqlite::Connection,
    conversation_id: ConversationId,
    allowed_forward: Option<ConversationId>,
) -> Result<bool, Error> {
    let merged: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_merges WHERE source_id=?)",
        params![conversation_id.to_string()],
        |row| row.get(0),
    )?;
    let forward = crate::redirect_target(conn, conversation_id.to_string(), false)?;
    if merged
        || forward.is_some_and(|target| Some(target) != allowed_forward.map(|id| id.to_string()))
    {
        return Err(Error::InvalidRequest("conversation has been redirected"));
    }
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE effective_conversation_id=?)",
        params![conversation_id.to_string()],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn save_recipientless_draft(
    conn: &rusqlite::Connection,
    update: ComposeDraftUpdate,
) -> Result<(ComposeDraft, ComposeDraft), Error> {
    let existing = crate::recipientless_draft(conn, None)?;
    let Some(existing) = existing else {
        let draft = insert_initial_draft(conn, ConversationId::new(), update)?;
        return Ok((blank_draft(&draft), draft));
    };
    if is_blank_payload(&update) {
        let draft = establish_recipientless_intent(conn, existing.clone())?;
        return Ok((existing, draft));
    }
    if !is_blank_draft(&existing) && !is_reusable_retired_draft(conn, &existing)? {
        return Err(moved_to(&existing));
    }
    let draft = update_existing_draft(conn, existing.clone(), update)?;
    Ok((existing, draft))
}

fn save_addressed_draft(
    conn: &rusqlite::Connection,
    update: ComposeDraftUpdate,
) -> Result<(ComposeDraft, ComposeDraft), Error> {
    let region = crate::conversation_match::identity_region(conn)?;
    let target = conversation_for_compose_recipients(
        conn,
        &update.recipients,
        ConversationId::new(),
        &region,
    )?;
    let Some(conversation_id) = target else {
        let draft = insert_initial_draft(conn, ConversationId::new(), update)?;
        return Ok((blank_draft(&draft), draft));
    };
    let existing = load_compose_draft(conn, "conversation_id", &conversation_id.to_string())?;
    let Some(existing) = existing else {
        let draft = insert_initial_draft(conn, conversation_id, update)?;
        return Ok((blank_draft(&draft), draft));
    };
    if is_blank_payload(&update) {
        let draft = establish_addressed_intent(conn, existing.clone(), update.recipients)?;
        return Ok((existing, draft));
    }
    if !is_blank_draft(&existing) && !is_reusable_retired_draft(conn, &existing)? {
        return Err(moved_to(&existing));
    }
    let draft = update_existing_draft(conn, existing.clone(), update)?;
    Ok((existing, draft))
}

fn blank_draft(draft: &ComposeDraft) -> ComposeDraft {
    ComposeDraft {
        draft_id: draft.draft_id,
        conversation_id: draft.conversation_id,
        text: String::new(),
        recipients: Vec::new(),
        attachment_ids: Vec::new(),
        route: None,
        revision: 0,
        group_name: None,
    }
}

fn establish_recipientless_intent(
    conn: &rusqlite::Connection,
    draft: ComposeDraft,
) -> Result<ComposeDraft, Error> {
    if !is_draft_only(conn, draft.draft_id)? {
        conn.execute(
            "UPDATE compose_drafts SET draft_only=1 WHERE draft_id=?",
            params![draft.draft_id.to_string()],
        )?;
    }
    Ok(draft)
}

fn establish_addressed_intent(
    conn: &rusqlite::Connection,
    mut draft: ComposeDraft,
    recipients: Vec<String>,
) -> Result<ComposeDraft, Error> {
    if is_draft_only(conn, draft.draft_id)? && draft.recipients == recipients {
        return Ok(draft);
    }
    draft.revision = draft.revision.checked_add(1).ok_or(Error::Database)?;
    draft.recipients = recipients;
    conn.execute(
        "UPDATE compose_drafts SET recipients=?,revision=?,draft_only=1 WHERE draft_id=?",
        params![
            json(&draft.recipients)?,
            to_i64(draft.revision)?,
            draft.draft_id.to_string(),
        ],
    )?;
    Ok(draft)
}

fn insert_initial_draft(
    conn: &rusqlite::Connection,
    conversation_id: ConversationId,
    update: ComposeDraftUpdate,
) -> Result<ComposeDraft, Error> {
    let draft = ComposeDraft {
        draft_id: DraftId::new(),
        conversation_id,
        text: update.text,
        recipients: update.recipients,
        attachment_ids: update.attachment_ids,
        route: update.route,
        revision: 0,
        group_name: update.group_name,
    };
    conn.execute(
        "INSERT INTO compose_drafts(draft_id,conversation_id,text,recipients,attachment_ids,route,revision,group_name,draft_only) VALUES(?,?,?,?,?,?,0,?,1)",
        params![
            draft.draft_id.to_string(),
            draft.conversation_id.to_string(),
            draft.text,
            json(&draft.recipients)?,
            json(&draft.attachment_ids)?,
            draft.route.as_ref().map(json).transpose()?,
            draft.group_name,
        ],
    )?;
    Ok(draft)
}

fn update_existing_draft(
    conn: &rusqlite::Connection,
    existing: ComposeDraft,
    update: ComposeDraftUpdate,
) -> Result<ComposeDraft, Error> {
    let revision = existing.revision.checked_add(1).ok_or(Error::Database)?;
    conn.execute(
        "UPDATE compose_drafts SET text=?,recipients=?,attachment_ids=?,route=?,revision=?,group_name=?,draft_only=1 WHERE draft_id=?",
        params![
            update.text,
            json(&update.recipients)?,
            json(&update.attachment_ids)?,
            update.route.as_ref().map(json).transpose()?,
            to_i64(revision)?,
            update.group_name.clone(),
            existing.draft_id.to_string(),
        ],
    )?;
    Ok(ComposeDraft {
        draft_id: existing.draft_id,
        conversation_id: existing.conversation_id,
        text: update.text,
        recipients: update.recipients,
        attachment_ids: update.attachment_ids,
        route: update.route,
        revision,
        group_name: update.group_name,
    })
}

fn is_blank_payload(draft: &ComposeDraftUpdate) -> bool {
    draft.text.is_empty() && draft.attachment_ids.is_empty() && draft.route.is_none()
}

fn is_blank_draft(draft: &ComposeDraft) -> bool {
    draft.text.is_empty() && draft.attachment_ids.is_empty() && draft.route.is_none()
}

fn is_reusable_retired_draft(
    conn: &rusqlite::Connection,
    draft: &ComposeDraft,
) -> Result<bool, Error> {
    Ok(draft.text.is_empty()
        && draft.attachment_ids.is_empty()
        && crate::draft_sync::is_retired_draft(conn, draft.draft_id)?)
}

fn moved_to(draft: &ComposeDraft) -> Error {
    Error::DraftMoved {
        draft_id: draft.draft_id,
        conversation_id: draft.conversation_id,
        current_revision: draft.revision,
    }
}
