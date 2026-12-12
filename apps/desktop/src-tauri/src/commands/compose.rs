//! Draft, compose-intent, send, cancellation and reaction IPC commands.

use crate::*;
use tauri::State;

/// Saves a draft and records a returned move only for the originating composer window.
pub(crate) async fn save_draft_for_window(
    state: &AppState,
    label: &str,
    session: Arc<Session>,
    input: DraftInput,
) -> BridgeResult<DraftView> {
    if label != tray::MAIN {
        let blank_recovery = input.id.is_empty()
            && input.conversation_id.is_empty()
            && input.expected_revision == "0";
        if blank_recovery {
            let bound_conversation = tray::composer_conversation(label)
                .is_some()
                .then(|| scoped_window_conversation(state, label, &session))
                .transpose()?
                .ok_or_else(window_error)?;
            let recovery_session = session.clone();
            let bound_draft_or_history_exists = blocking(move || {
                let bound_draft_exists = recovery_session
                    .client
                    .compose_drafts()
                    .map_err(core_error)?
                    .iter()
                    .any(|draft| draft.conversation_id == bound_conversation);
                let bound_history_exists = recovery_session
                    .client
                    .latest_message(bound_conversation)
                    .map_err(core_error)?
                    .is_some();
                Ok(bound_draft_exists || bound_history_exists)
            })
            .await?;
            if bound_draft_or_history_exists {
                return Err(window_error());
            }
        } else {
            effective_composer_conversation(
                state,
                label,
                &session,
                Some(input.conversation_id.as_str()),
            )?;
        }
    }
    let requested_conversation = input.conversation_id.clone();
    let admitted = session.network_draft_generation();
    let result = blocking({
        let session = session.clone();
        move || session.save_draft_as_of(&input, admitted)
    })
    .await;
    if let Ok(draft) = &result {
        if draft.conversation_id != requested_conversation {
            remember_composer_target(state, label, &session, &draft.conversation_id);
        }
    } else if let Err(error) = &result {
        remember_composer_move(state, label, &session, error);
        if error.code == "draft-moved" {
            session.notify();
        }
    }
    result
}

/// Returns only windows allowed to receive a successful saved draft's sanitized view.
/// Composer windows are restricted to their source conversation or their own
/// locally observed move for this binding.
pub(crate) fn draft_event_target_labels_after_save<'a>(
    state: &AppState,
    session: &Session,
    save: &BridgeResult<DraftView>,
    app_locked: bool,
    session_current: bool,
    labels: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    if app_locked || !session_current {
        return Vec::new();
    }
    let Ok(draft) = save else {
        return Vec::new();
    };
    let Ok(conversation) = ConversationId::from_str(&draft.conversation_id) else {
        return Vec::new();
    };
    let Ok(scopes) = state.composer_scopes.lock() else {
        return labels
            .into_iter()
            .filter(|label| *label == tray::MAIN)
            .map(str::to_owned)
            .collect();
    };
    labels
        .into_iter()
        .filter(|label| {
            if *label == tray::MAIN {
                return true;
            }
            let Some(source) = tray::composer_conversation(label) else {
                return false;
            };
            composer_scope::effective_conversation(
                source,
                scopes.get(*label),
                &session.binding,
                source,
            ) == Some(conversation)
        })
        .map(str::to_owned)
        .collect()
}

pub(crate) fn emit_saved_draft(
    app: &tauri::AppHandle,
    state: &AppState,
    session: &Session,
    save: &BridgeResult<DraftView>,
    session_current: bool,
) {
    let windows = app.webview_windows();
    for label in draft_event_target_labels_after_save(
        state,
        session,
        save,
        state.app_locked.load(Ordering::Acquire),
        session_current,
        windows.keys().map(String::as_str),
    ) {
        if state.app_locked.load(Ordering::Acquire) {
            break;
        }
        if let Ok(draft) = save {
            let _ = app.emit_to(label, DRAFT_EVENT, draft);
        }
    }
}

pub(crate) async fn session_for_update_flush(state: &AppState) -> BridgeResult<Arc<Session>> {
    state
        .uncancelled_session()
        .await
        .ok_or_else(BridgeError::no_session)
}

#[tauri::command]
pub(crate) async fn save_draft(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    input: DraftInput,
) -> BridgeResult<DraftView> {
    // The lifecycle reservation permits only the already-open session for a captured webview
    // that still owes its update draft flush. It must not create or replace a session.
    let update_flush = lifecycle::update_flush_pending(window.app_handle(), window.label());
    let (_operation, session) = if update_flush {
        let session = session_for_update_flush(&state).await?;
        (None, session)
    } else {
        let operation = admit_update_operation(&state)?;
        let session = state.require_session_admitted(&operation).await?;
        (Some(operation), session)
    };
    let save = save_draft_for_window(&state, window.label(), session.clone(), input).await;
    let session_current = save.is_ok() && session_is_current(&state, &session).await;
    if session_current {
        if let Ok(draft) = &save {
            sync::schedule_draft_push_after_save(session.clone(), draft.id.clone()).await;
        }
    }
    emit_saved_draft(
        window.app_handle(),
        &state,
        &session,
        &save,
        session_current,
    );
    save
}

#[tauri::command]
pub(crate) async fn discard_draft(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    input: DiscardDraftInput,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    let conversation_id = input.conversation_id.clone();
    let binding = session.binding.clone();
    blocking(move || session.discard_draft(&input)).await?;
    if let Err(error) = heads_runtime::forget_deleted_conversation(&app, &binding, &conversation_id)
    {
        eprintln!(
            "could not clear deleted conversation pin: {}",
            error.message
        );
    }
    close_deleted_composers(&app, &state, &conversation_id);
    Ok(())
}

#[tauri::command]
pub(crate) async fn begin_compose_intent(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    input: compose::BeginComposeIntentInput,
) -> BridgeResult<DraftView> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || session.begin_compose_intent(&input)).await
}

#[tauri::command]
pub(crate) async fn end_compose_intent(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    input: compose::EndComposeIntentInput,
) -> BridgeResult<DraftView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let source = input.conversation_id.clone();
    let returning = input.return_to_conversation_id.is_some();
    let result =
        end_compose_intent_for_window(&state, window.label(), session.clone(), input).await;
    if returning && result.is_ok() {
        if let Err(error) = heads_runtime::forget_deleted_conversation(
            window.app_handle(),
            &session.binding,
            &source,
        ) {
            eprintln!(
                "could not clear deleted conversation pin: {}",
                error.message
            );
        }
        close_deleted_composers(window.app_handle(), &state, &source);
    }
    let current = result.is_ok() && session_is_current(&state, &session).await;
    if current {
        if let Ok(draft) = &result {
            sync::schedule_draft_push_after_save(session.clone(), draft.id.clone()).await;
        }
    }
    emit_saved_draft(window.app_handle(), &state, &session, &result, current);
    result
}

pub(crate) async fn end_compose_intent_for_window(
    state: &AppState,
    label: &str,
    session: Arc<Session>,
    input: compose::EndComposeIntentInput,
) -> BridgeResult<DraftView> {
    if input.return_to_conversation_id.is_some() {
        require_main(label)?;
    } else if label != tray::MAIN {
        let requested =
            ConversationId::from_str(&input.conversation_id).map_err(|_| window_error())?;
        if effective_composer_conversation(state, label, &session, Some(&input.conversation_id))?
            != Some(requested)
        {
            return Err(window_error());
        }
    }
    if label == tray::MAIN {
        return blocking(move || session.end_compose_intent(&input)).await;
    }
    let checked = session.clone();
    blocking(move || session.end_compose_intent(&input))
        .await
        .map_err(|error| scoped_move_refusal(state, label, &checked, error))
}

#[tauri::command]
pub(crate) async fn request_group_member_change(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    input: peppy_desktop_api::group_member_change::GroupMemberChangeInput,
) -> BridgeResult<peppy_desktop_api::group_member_change::GroupMemberChangeResultView> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || session.request_group_member_change(&input)).await
}

#[tauri::command]
pub(crate) async fn dismiss_group_member_change(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    request_id: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || session.dismiss_group_member_change(&request_id)).await
}

#[tauri::command]
pub(crate) async fn request_group_name_change(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    input: peppy_desktop_api::group_name_change::GroupNameChangeInput,
) -> BridgeResult<peppy_desktop_api::group_name_change::GroupNameChangeResultView> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || session.request_group_name_change(&input)).await
}

#[tauri::command]
pub(crate) async fn dismiss_group_name_change(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    request_id: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || session.dismiss_group_name_change(&request_id)).await
}

#[tauri::command]
pub(crate) async fn resolve_draft_conflict(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    draft_id: String,
    keep_branch_id: Option<String>,
) -> BridgeResult<DraftView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let draft_id = DraftId::from_str(&draft_id)
        .map_err(|_| BridgeError::new("invalid-draft", "The draft ID is invalid."))?;
    require_draft_notice_window_scope(&state, window.label(), &session, draft_id).await?;
    let resolving_session = session.clone();
    let draft = blocking(move || {
        resolve_draft_conflict_view(&resolving_session, draft_id, keep_branch_id.as_deref())
    })
    .await?;
    Ok(draft)
}

pub(crate) fn resolve_draft_conflict_view(
    session: &Session,
    draft_id: DraftId,
    keep_branch_id: Option<&str>,
) -> BridgeResult<DraftView> {
    let branch_id = keep_branch_id
        .map(uuid::Uuid::parse_str)
        .transpose()
        .map_err(|_| BridgeError::new("invalid-draft", "The conflict branch ID is invalid."))?;
    let conflict_attachment_ids = session
        .client
        .draft_sync_status(draft_id)
        .map_err(core_error)?
        .conflicts
        .into_iter()
        .flat_map(|conflict| conflict.attachment_ids)
        .collect();
    let draft = session
        .client
        .resolve_draft_conflict(draft_id, branch_id)
        .map_err(core_error)?;
    session.notify();
    draft_view_with_conflict_attachments(session, &draft, conflict_attachment_ids)
}

pub(crate) fn draft_view_with_conflict_attachments(
    session: &Session,
    draft: &peppy_client_core::ComposeDraft,
    conflict_attachment_ids: Vec<AttachmentId>,
) -> BridgeResult<DraftView> {
    let mut view = session.draft_view(draft)?;
    let attachments = view.attachments.get_or_insert_default();
    let mut included: HashSet<_> = attachments
        .iter()
        .map(|attachment| attachment.id.clone())
        .collect();
    let errors = session
        .transfer_errors
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    for id in conflict_attachment_ids {
        if !included.insert(id.to_string()) {
            continue;
        }
        let attachment = match session.client.attachment_info(id) {
            Ok(info) => dto::attachment_view(&info, errors.get(&id).cloned(), None),
            Err(_) => session::missing_draft_attachment_view(id, None),
        };
        attachments.push(attachment);
    }
    Ok(view)
}

#[tauri::command]
pub(crate) async fn acknowledge_draft_notice(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    draft_id: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let draft_id = DraftId::from_str(&draft_id)
        .map_err(|_| BridgeError::new("invalid-draft", "The draft ID is invalid."))?;
    require_draft_notice_window_scope(&state, window.label(), &session, draft_id).await?;
    blocking(move || {
        session
            .client
            .acknowledge_draft_notice(draft_id)
            .map_err(core_error)
    })
    .await
}

pub(crate) fn close_deleted_composers(
    app: &tauri::AppHandle,
    state: &AppState,
    conversation_id: &str,
) {
    let windows = app.webview_windows();
    for label in deleted_composer_labels(state, conversation_id, windows.keys().map(String::as_str))
    {
        let _ = lifecycle::request_window(app, &label, lifecycle::Action::Close);
    }
}

pub(crate) fn deleted_composer_labels<'a>(
    state: &AppState,
    conversation_id: &str,
    labels: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let Ok(deleted) = ConversationId::from_str(conversation_id) else {
        return Vec::new();
    };
    let moved = state.composer_scopes.lock().ok();
    labels
        .into_iter()
        .filter(|label| {
            let matches_source =
                tray::composer_conversation(label).is_some_and(|source| source == deleted);
            let matches_moved = moved
                .as_ref()
                .and_then(|scopes| scopes.get(*label))
                .is_some_and(|scope| scope.conversation == deleted);
            matches_source || matches_moved
        })
        .map(str::to_owned)
        .collect()
}

/// Sends a draft through the same scoped path as the Tauri command.
pub(crate) async fn draft_contains_attachments(
    session: &Arc<Session>,
    input: &DraftInput,
) -> BridgeResult<bool> {
    let session = session.clone();
    let draft_id = input.id.clone();
    blocking(move || {
        let draft_id = DraftId::from_str(&draft_id)
            .map_err(|_| BridgeError::new("invalid-request", "The draft ID is invalid."))?;
        Ok(session
            .client
            .compose_draft(draft_id)
            .map_err(core_error)?
            .is_some_and(|draft| !draft.attachment_ids.is_empty()))
    })
    .await
}

pub(crate) fn copy_draft_input(input: &DraftInput) -> DraftInput {
    DraftInput {
        id: input.id.clone(),
        conversation_id: input.conversation_id.clone(),
        text: input.text.clone(),
        recipient_ids: input.recipient_ids.clone(),
        attachment_ids: input.attachment_ids.clone(),
        gateway_id: input.gateway_id.clone(),
        sim_id: input.sim_id.clone(),
        expected_revision: input.expected_revision.clone(),
        group_name: input.group_name.clone(),
        expected_member_revision: input.expected_member_revision.clone(),
        group_create_confirm_duplicate: input.group_create_confirm_duplicate,
        reply_to: input.reply_to.clone(),
    }
}

pub(crate) type DraftSendGateResult =
    Result<peppy_client_core::DraftSendGate, peppy_client_core::Error>;

/// Runs the core send gate; the inner result keeps `DraftNotSynced` distinguishable.
pub(crate) fn gate_draft_send(
    session: &Session,
    input: &DraftInput,
) -> BridgeResult<DraftSendGateResult> {
    let (gateways, known) = session.gateways();
    let draft_id = DraftId::from_str(&input.id)
        .map_err(|_| BridgeError::new("invalid-draft", "Save the draft before sending it."))?;
    let expected_revision = input
        .expected_revision
        .parse()
        .map_err(|_| BridgeError::new("invalid-draft", "The draft revision is invalid."))?;
    let parts = compose::prepared_draft_send_parts(
        &session.client,
        input,
        known.then_some(gateways.as_slice()),
    )
    .map_err(session::compose_error)?;
    let group = compose::prepared_draft_send_group(input).map_err(session::compose_error)?;
    let reply_to = compose::draft_reply_target(input).map_err(session::compose_error)?;
    match session.client.begin_draft_send_for_group_with_reply(
        draft_id,
        expected_revision,
        parts,
        group,
        reply_to,
    ) {
        Err(error) if compose::is_reply_target_refusal(&error) => {
            Err(session::compose_error(compose::reply_target_unavailable()))
        }
        gate => Ok(gate),
    }
}

pub(crate) fn terminated_draft_send_error(
    reason: peppy_client_core::DraftTerminalReasonCore,
) -> BridgeError {
    use peppy_client_core::DraftTerminalReasonCore as Reason;
    match reason {
        Reason::Sent => BridgeError::new("draft-sent", "This synced draft was already sent."),
        Reason::Discarded => {
            BridgeError::new("draft-discarded", "This synced draft was discarded.")
        }
        Reason::Expired => BridgeError::new(
            "draft-expired",
            "This synced draft expired before it could be sent.",
        ),
    }
}

/// Pushes a synced draft's pending revision now instead of waiting for the worker, then
/// re-runs the send gate once. Never sends over a concurrent remote edit or a terminal draft.
pub(crate) async fn push_and_regate_draft_send(
    session: &Arc<Session>,
    input: &DraftInput,
    trace: u64,
) -> BridgeResult<peppy_client_core::DraftSendGate> {
    let draft_id = DraftId::from_str(&input.id)
        .map_err(|_| BridgeError::new("invalid-draft", "Save the draft before sending it."))?;
    let expected_revision = input
        .expected_revision
        .parse()
        .map_err(|_| BridgeError::new("invalid-draft", "The draft revision is invalid."))?;
    match sync::push_draft_now(session, draft_id, expected_revision, trace).await {
        Err(error) if error.code == "offline" => {
            return Err(BridgeError::new(
                "draft-sync-offline",
                "Reconnect to check this draft before sending.",
            ));
        }
        Err(error) => return Err(error),
        Ok(sync::DraftPushNow::Accepted { conflict: true, .. }) => {
            session.request_work();
            return Err(BridgeError::new(
                "draft-review-required",
                "Another device changed this draft. Review the versions before sending.",
            ));
        }
        Ok(sync::DraftPushNow::Terminated(reason)) => {
            session.notify();
            return Err(terminated_draft_send_error(reason));
        }
        Ok(sync::DraftPushNow::Transient) => {
            return Err(BridgeError::new(
                "server-unavailable",
                "The server could not sync this draft. Try again.",
            ));
        }
        Ok(
            sync::DraftPushNow::Accepted {
                conflict: false, ..
            }
            | sync::DraftPushNow::NotPushed,
        ) => {}
    }
    let c = session.client.clone();
    let review_required =
        blocking(move || c.draft_send_review_required(draft_id).map_err(core_error)).await?;
    if review_required {
        session.request_work();
        return Err(BridgeError::new(
            "draft-review-required",
            "Another device changed this draft. Review the versions before sending.",
        ));
    }
    let gate_session = session.clone();
    let gate_input = copy_draft_input(input);
    match blocking(move || gate_draft_send(&gate_session, &gate_input)).await? {
        Ok(remote) => Ok(remote),
        Err(peppy_client_core::Error::DraftNotSynced) => Err(BridgeError::new(
            "draft-syncing",
            "This draft could not be synced. Try sending again.",
        )),
        Err(error) => Err(core_error(error)),
    }
}

pub(crate) async fn refuse_pre_post(
    session: &Arc<Session>,
    gate: &peppy_client_core::DraftSendGate,
    expected_revision: u64,
    error: BridgeError,
) -> BridgeResult<BridgeError> {
    let Some(remote) = &gate.remote else {
        return Ok(error);
    };
    if gate.reused_intent {
        session.request_work();
        let message =
            "An earlier send could not be confirmed. Check this draft before sending again.";
        return Ok(if remote.expected_revision == expected_revision {
            BridgeError::new("draft-send-unconfirmed", message)
        } else {
            BridgeError::new("draft-earlier-send-unconfirmed", message)
        });
    }
    let client = session.client.clone();
    let draft_id = remote.draft_id;
    let command_id = remote.command_id;
    blocking(move || {
        client
            .abort_draft_send_intent(draft_id, command_id)
            .map_err(core_error)
    })
    .await?;
    Ok(error)
}

pub(crate) async fn send_draft_for_window(
    state: &AppState,
    label: &str,
    session: Arc<Session>,
    input: DraftInput,
) -> BridgeResult<SendResultView> {
    // A network draft is in memory and sends as a network request. The carrier preflight (phone or
    // SIM, persisted draft) does not apply, so it is skipped.
    if let Some(conversation) = session.network_draft_target(&input.conversation_id)? {
        if label != tray::MAIN {
            let scoped = effective_composer_conversation(
                state,
                label,
                &session,
                Some(input.conversation_id.as_str()),
            )?;
            if scoped.is_some_and(|scoped| scoped != conversation) {
                return Err(BridgeError::new(
                    "invalid-draft",
                    "The draft does not belong to this conversation.",
                ));
            }
        }
        let admitted = session.network_draft_generation();
        return blocking(move || session.send_draft_as_of(&input, admitted)).await;
    }
    use diagnostics::drafts::{record, Reason, Stage};
    let trace = diagnostics::drafts::new_send_trace();
    record(trace, Stage::Preflight, Reason::Started, None);
    let mut dispatched = false;
    let draft_id = input.id.clone();
    let conversation_id = input.conversation_id.clone();
    let mut result =
        send_draft_for_window_traced(state, label, session.clone(), input, trace, &mut dispatched)
            .await;
    if label != tray::MAIN
        && result.as_ref().is_err_and(|error| {
            matches!(
                error.code,
                "draft-sent" | "draft-discarded" | "draft-expired"
            )
        })
    {
        let check = async {
            let conversation =
                effective_composer_conversation(state, label, &session, Some(&conversation_id))?;
            let id = DraftId::from_str(&draft_id).map_err(|_| {
                BridgeError::new("invalid-draft", "Save the draft before sending it.")
            })?;
            let c = session.client.clone();
            let source =
                blocking(move || c.compose_draft_source_conversation(id).map_err(core_error))
                    .await?;
            if source.is_some_and(|source| Some(source) != conversation) {
                return Err(BridgeError::new(
                    "invalid-draft",
                    "The draft does not belong to this conversation.",
                ));
            }
            Ok(())
        }
        .await;
        if let Err(error) = check {
            result = Err(error);
        }
    }
    if let Err(error) = &result {
        record_preflight_failure(trace, dispatched, error);
    }
    result
}

pub(crate) fn record_preflight_failure(trace: u64, dispatched: bool, error: &BridgeError) {
    if !dispatched {
        use diagnostics::drafts::{record, Reason, Stage};
        let reason = match error.code {
            "draft-syncing" => Reason::Busy,
            "server-unavailable" => Reason::Transient,
            "draft-sync-media-pending" => Reason::MediaPending,
            "draft-sync-offline" => Reason::Offline,
            "stale-draft" | "draft-moved" => Reason::Stale,
            "draft-review-required" | "draft-revision-not-head" => Reason::Review,
            "draft-sync-rejected" => Reason::Rejected,
            "draft-send-unconfirmed" | "draft-earlier-send-unconfirmed" => Reason::Inconclusive,
            "draft-sent" => Reason::Sent,
            "draft-discarded" => Reason::Discarded,
            "draft-expired" => Reason::Expired,
            "session-changed" => Reason::Cancelled,
            _ => Reason::Other,
        };
        record(trace, Stage::Preflight, reason, None);
    }
}

pub(crate) async fn send_draft_for_window_traced(
    state: &AppState,
    label: &str,
    session: Arc<Session>,
    input: DraftInput,
    trace: u64,
    dispatched: &mut bool,
) -> BridgeResult<SendResultView> {
    use diagnostics::drafts::{record, Reason, Stage};
    let preflight_started = std::time::Instant::now();
    let scoped_conversation = if label != tray::MAIN {
        effective_composer_conversation(
            state,
            label,
            &session,
            Some(input.conversation_id.as_str()),
        )?
    } else {
        None
    };
    let draft_id = DraftId::from_str(&input.id)
        .map_err(|_| BridgeError::new("invalid-draft", "Save the draft before sending it."))?;
    if let Some(conversation) = scoped_conversation {
        let c = session.client.clone();
        let source = blocking(move || {
            c.compose_draft_source_conversation(draft_id)
                .map_err(core_error)
        })
        .await?;
        match source {
            Some(source) if source == conversation => {}
            Some(_) => {
                return Err(BridgeError::new(
                    "invalid-draft",
                    "The draft does not belong to this conversation.",
                ));
            }
            None => return Err(core_error(peppy_client_core::Error::NotFound)),
        }
    }
    let draft_lock = session.draft_push_lock(draft_id);
    let started = std::time::Instant::now();
    #[cfg(test)]
    if let Some(wait) = &session.draft_send_wait {
        wait.notify_one();
    }
    let lock_wait = async {
        #[cfg(test)]
        if session.draft_send_wait.is_some() {
            return Ok::<_, tokio::time::error::Elapsed>(draft_lock.lock().await);
        }
        tokio::time::timeout(sync::DRAFT_SEND_PUSH_LOCK_WAIT, draft_lock.lock()).await
    };
    let _draft_guard = match tokio::select! {
        _ = session.cancel.cancelled() => return Err(BridgeError::new("session-changed", "The session changed before sending.")),
        result = lock_wait => result,
    } {
        Ok(guard) => {
            record(
                trace,
                Stage::Wait,
                Reason::Ready,
                Some(started.elapsed().as_millis().min(i64::MAX as u128) as i64),
            );
            guard
        }
        Err(_) => {
            record(
                trace,
                Stage::Wait,
                Reason::Busy,
                Some(started.elapsed().as_millis().min(i64::MAX as u128) as i64),
            );
            return Err(BridgeError::new(
                "draft-syncing",
                "This draft is still syncing. Try again.",
            ));
        }
    };
    if let Some(conversation) = scoped_conversation {
        let c = session.client.clone();
        let source = blocking(move || {
            c.compose_draft_source_conversation(draft_id)
                .map_err(core_error)
        })
        .await?;
        if source.is_some_and(|source| source != conversation) {
            return Err(BridgeError::new(
                "invalid-draft",
                "The draft does not belong to this conversation.",
            ));
        }
    }
    let c = session.client.clone();
    if let Some(reason) =
        blocking(move || c.draft_terminal_reason(draft_id).map_err(core_error)).await?
    {
        session.request_work();
        return Err(terminated_draft_send_error(reason));
    }
    let prepared = blocking({
        let session = session.clone();
        move || {
            session.check_draft_media_distribution(&input, true)?;
            let (gateways, known) = session.gateways();
            compose::prepare_draft_send(
                &session.client,
                &input,
                known.then_some(gateways.as_slice()),
            )
            .map_err(session::compose_error)
        }
    })
    .await?;
    let input = match prepared {
        compose::PreparedDraftSend::Ready(input) => input,
        compose::PreparedDraftSend::Refused(view) => return Ok(view),
    };
    if draft_contains_attachments(&session, &input).await? {
        attachment_retention::ensure_negotiated(&session)?;
    }
    let binding = session.binding.clone();
    let expected_revision = input
        .expected_revision
        .parse::<u64>()
        .map_err(|_| BridgeError::new("invalid-draft", "The draft revision is invalid."))?;
    sync::record_joined_draft_push(&session, draft_id, expected_revision, trace);
    let c = session.client.clone();
    blocking(move || {
        c.pending_draft_push_for(draft_id, Some(expected_revision))
            .map(|_| ())
            .map_err(core_error)
    })
    .await?;
    let c = session.client.clone();
    let has_core_conflicts =
        blocking(move || c.draft_send_review_required(draft_id).map_err(core_error)).await?;
    if has_core_conflicts {
        session.request_work();
        return Err(BridgeError::new(
            "draft-review-required",
            "Another device changed this draft. Review the versions before sending.",
        ));
    }
    let gate = blocking({
        let session = session.clone();
        let input = copy_draft_input(&input);
        move || gate_draft_send(&session, &input)
    })
    .await?;
    let mut send_gate = match gate {
        Ok(gate) => gate,
        Err(peppy_client_core::Error::DraftNotSynced) => {
            push_and_regate_draft_send(&session, &input, trace).await?
        }
        Err(error) => return Err(core_error(error)),
    };
    let c = session.client.clone();
    let conflict_check =
        blocking(move || c.draft_send_review_required(draft_id).map_err(core_error)).await;
    let conflict = match conflict_check {
        Ok(conflict) => conflict,
        Err(error) => {
            return Err(refuse_pre_post(&session, &send_gate, expected_revision, error).await?)
        }
    };
    if conflict {
        session.request_work();
        return Err(refuse_pre_post(
            &session,
            &send_gate,
            expected_revision,
            BridgeError::new(
                "draft-review-required",
                "Another device changed this draft. Review the versions before sending.",
            ),
        )
        .await?);
    }
    if let Some(remote) = send_gate.remote.clone() {
        if expected_revision != remote.expected_revision {
            let proof = sync::push_draft_now(&session, draft_id, expected_revision, trace).await;
            if matches!(
                &proof,
                Ok(sync::DraftPushNow::Accepted { conflict: true, .. })
            ) {
                session.request_work();
                return Err(BridgeError::new(
                    "draft-earlier-send-unconfirmed",
                    "An earlier send could not be confirmed. Check this draft before sending again.",
                ));
            }
            if matches!(&proof, Ok(sync::DraftPushNow::Terminated(_))) {
                session.notify();
                return Err(BridgeError::new(
                    "draft-earlier-send-unconfirmed",
                    "An earlier send could not be confirmed. Check this draft before sending again.",
                ));
            }
            if let Err(error) = &proof {
                if matches!(
                    error.code,
                    "stale-draft" | "draft-moved" | "draft-sync-rejected"
                ) {
                    return Err(refuse_pre_post(
                        &session,
                        &send_gate,
                        expected_revision,
                        error.clone(),
                    )
                    .await?);
                }
            }
            if !matches!(
                proof,
                Ok(sync::DraftPushNow::Accepted {
                    conflict: false,
                    ..
                })
            ) {
                session.request_work();
                return Err(BridgeError::new(
                    "draft-earlier-send-unconfirmed",
                    "An earlier send could not be confirmed. Check this draft before sending again.",
                ));
            }
            let gate_session = session.clone();
            let gate_input = copy_draft_input(&input);
            send_gate = blocking(move || gate_draft_send(&gate_session, &gate_input))
                .await?
                .map_err(core_error)?;
            if !send_gate.remote.as_ref().is_some_and(|next| {
                next.expected_revision == expected_revision && next.command_id != remote.command_id
            }) {
                session.request_work();
                return Err(BridgeError::new(
                    "draft-earlier-send-unconfirmed",
                    "An earlier send could not be confirmed. Check this draft before sending again.",
                ));
            }
        }
    }
    if session.cancel.is_cancelled() {
        return Err(refuse_pre_post(
            &session,
            &send_gate,
            expected_revision,
            BridgeError::new("session-changed", "The session changed before sending."),
        )
        .await?);
    }
    let result: BridgeResult<(BridgeResult<SendResultView>, Option<String>)> = if let Some(remote) =
        send_gate.remote.clone()
    {
        if expected_revision != remote.expected_revision {
            session.request_work();
            return Err(BridgeError::new(
                "draft-earlier-send-unconfirmed",
                "An earlier send could not be confirmed. Check this draft before sending again.",
            ));
        }
        let request = peppy_hosted_api::drafts::AcceptDraftSendRequest {
            revision_id: remote.revision_id,
            command_id: remote.command_id.0,
        };
        if session.cancel.is_cancelled() {
            return Err(refuse_pre_post(
                &session,
                &send_gate,
                expected_revision,
                BridgeError::new("session-changed", "The session changed before sending."),
            )
            .await?);
        }
        let c = session.client.clone();
        let expected_revision = remote.expected_revision;
        let still_current = blocking(move || {
            let pending = c
                .pending_draft_push_for(draft_id, Some(expected_revision))
                .map_err(core_error)?;
            if c.draft_send_review_required(draft_id).map_err(core_error)? {
                return Err(BridgeError::new(
                    "draft-review-required",
                    "Another device changed this draft. Review the versions before sending.",
                ));
            }
            if !matches!(pending, peppy_client_core::DraftSendPush::NotPending) {
                return Err(BridgeError::new(
                    "draft-syncing",
                    "This draft is still syncing. Try again.",
                ));
            }
            Ok(())
        })
        .await;
        if let Err(error) = still_current {
            session.request_work();
            return Err(refuse_pre_post(&session, &send_gate, expected_revision, error).await?);
        }
        if session.cancel.is_cancelled() {
            return Err(refuse_pre_post(
                &session,
                &send_gate,
                expected_revision,
                BridgeError::new("session-changed", "The session changed before sending."),
            )
            .await?);
        }
        record(
            trace,
            Stage::Preflight,
            Reason::Ready,
            Some(
                preflight_started
                    .elapsed()
                    .as_millis()
                    .min(i64::MAX as u128) as i64,
            ),
        );
        *dispatched = true;
        record(trace, Stage::Post, Reason::Started, None);
        match session
            .api
            .post_draft_send::<_, peppy_hosted_api::drafts::AcceptDraftSendResponse>(
                &format!("/v1/drafts/{}/send", remote.draft_id),
                &request,
            )
            .await
        {
            Ok(response) if response.command_id == remote.command_id.0 => {
                if response.duplicate {
                    record(trace, Stage::Post, Reason::Duplicate, None);
                }
                record(trace, Stage::Post, Reason::Accepted, None);
                let queue_session = session.clone();
                let conversation_id = input.conversation_id.clone();
                let queued = blocking(move || {
                    compose::send_draft_accepted(&queue_session.client, &input, remote.command_id)
                        .map_err(session::compose_error)
                })
                .await;
                match queued {
                    Ok(sent) if sent.accepted => Ok((
                        Ok(sent),
                        (!conversation_id.is_empty()).then_some(conversation_id),
                    )),
                    _ => {
                        record(trace, Stage::Queue, Reason::Failed, None);
                        session.request_work();
                        Ok((
                            Err(BridgeError::new(
                                "draft-send-unconfirmed",
                                "The send was accepted but could not be saved locally. Check this draft before sending again.",
                            ).with_submitted_revision(expected_revision)),
                            None,
                        ))
                    }
                }
            }
            Ok(_) => {
                record(trace, Stage::Post, Reason::Inconclusive, None);
                session.request_work();
                Ok((
                    Err(BridgeError::new(
                        "draft-send-unconfirmed",
                        "The send could not be confirmed. Check this draft before sending again.",
                    )
                    .with_submitted_revision(expected_revision)),
                    None,
                ))
            }
            Err(error)
                if !send_gate.reused_intent
                    && (error.is_status(403, "operation_not_permitted")
                        || error.is_status(401, "invalid_bearer")
                        || error.is_status(401, "missing_bearer")) =>
            {
                let revoked = error.is_status(401, "invalid_bearer")
                    || error.is_status(401, "missing_bearer");
                record(trace, Stage::Post, Reason::Rejected, None);
                session.request_work();
                let client = session.client.clone();
                blocking(move || {
                    client
                        .abort_draft_send_intent(remote.draft_id, remote.command_id)
                        .map_err(core_error)
                })
                .await?;
                Ok((
                    Err(if revoked {
                        crate::net::NetError::Revoked.into()
                    } else {
                        error.into()
                    }),
                    None,
                ))
            }
            Err(error) if permanent_draft_send_rejection(&error).is_some() => {
                record(trace, Stage::Post, Reason::Rejected, None);
                let error = permanent_draft_send_rejection(&error).expect("checked above");
                session.request_work();
                let session = session.clone();
                blocking(move || {
                    session
                        .client
                        .abort_draft_send_intent(remote.draft_id, remote.command_id)
                        .map_err(core_error)
                })
                .await?;
                Ok((Err(error), None))
            }
            Err(_) => {
                record(trace, Stage::Post, Reason::Inconclusive, None);
                session.request_work();
                Ok((
                    Err(BridgeError::new(
                        "draft-send-unconfirmed",
                        "The send could not be confirmed. Check this draft before sending again.",
                    )
                    .with_submitted_revision(expected_revision)),
                    None,
                ))
            }
        }
    } else {
        record(
            trace,
            Stage::Preflight,
            Reason::Local,
            Some(
                preflight_started
                    .elapsed()
                    .as_millis()
                    .min(i64::MAX as u128) as i64,
            ),
        );
        let s = session.clone();
        Ok(blocking(move || {
            let conversation_id = if input.conversation_id.is_empty() {
                peppy_client_core::DraftId::from_str(&input.id)
                    .ok()
                    .and_then(|draft_id| s.client.compose_draft(draft_id).ok().flatten())
                    .map(|draft| draft.conversation_id.to_string())
            } else {
                Some(input.conversation_id.clone())
            };
            let result = s.send_draft(&input);
            Ok((result, conversation_id))
        })
        .await?)
    };
    let (result, conversation_id) = result?;
    if result.as_ref().is_ok_and(|sent| sent.accepted) {
        record(trace, Stage::Queue, Reason::Committed, None);
    }
    if result.as_ref().is_ok_and(|sent| sent.accepted) {
        if let Some(conversation_id) = conversation_id {
            state.record_recent(&binding, &conversation_id);
        }
    }
    if let Err(error) = &result {
        remember_composer_move(state, label, &session, error);
        if error.code == "draft-moved" {
            session.notify();
        }
    } else {
        session.notify();
    }
    result
}

pub(crate) fn permanent_draft_send_rejection(error: &crate::net::NetError) -> Option<BridgeError> {
    match error {
        crate::net::NetError::Status {
            status: 409,
            code: Some(code),
        } if code == "draft_already_sent" => Some(BridgeError::new(
            "draft-already-sent",
            "This synced draft was already sent.",
        )),
        crate::net::NetError::Status {
            status: 409,
            code: Some(code),
        } if code == "draft_revision_not_head" => Some(BridgeError::new(
            "draft-revision-not-head",
            "This draft changed before it could be sent. Review the latest version.",
        )),
        crate::net::NetError::Status {
            status: 410,
            code: Some(code),
        } if code == "draft_sent" => Some(BridgeError::new(
            "draft-sent",
            "This synced draft was already sent.",
        )),
        crate::net::NetError::Status {
            status: 410,
            code: Some(code),
        } if code == "draft_discarded" => Some(BridgeError::new(
            "draft-discarded",
            "This synced draft was discarded.",
        )),
        crate::net::NetError::Status {
            status: 410,
            code: Some(code),
        } if code == "draft_expired" => Some(BridgeError::new(
            "draft-expired",
            "This synced draft expired before it could be sent.",
        )),
        _ => None,
    }
}

#[cfg(test)]
mod draft_send_rejection_tests {
    use super::*;

    #[test]
    fn only_documented_terminal_responses_abort_a_send_intent() {
        for (status, code, expected) in [
            (409, "draft_already_sent", "draft-already-sent"),
            (409, "draft_revision_not_head", "draft-revision-not-head"),
            (410, "draft_sent", "draft-sent"),
            (410, "draft_discarded", "draft-discarded"),
            (410, "draft_expired", "draft-expired"),
        ] {
            assert_eq!(
                permanent_draft_send_rejection(&crate::net::NetError::Status {
                    status,
                    code: Some(code.into()),
                })
                .map(|error| error.code),
                Some(expected)
            );
        }
        assert!(
            permanent_draft_send_rejection(&crate::net::NetError::Status {
                status: 500,
                code: Some("draft_expired".into()),
            })
            .is_none()
        );
    }
}

pub(crate) fn unix_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Loads the cleared row that an accepted send retained so every matching composer converges on
/// the host draft. Returns nothing for rejected sends and unreadable rows: the send already stands.
/// The `send_draft` wrapper's view of the cleared draft. A network send's draft lives in memory and
/// was never a carrier draft, so it does no carrier lookup.
pub(crate) fn cleared_draft_after_send_for_conversation(
    session: &Session,
    draft_id: &str,
    conversation_id: &str,
    accepted: bool,
) -> Option<DraftView> {
    if session
        .network_draft_target(conversation_id)
        .ok()
        .flatten()
        .is_some()
    {
        return None;
    }
    cleared_draft_after_accepted_send(session, draft_id, accepted)
}

pub(crate) fn cleared_draft_after_accepted_send(
    session: &Session,
    draft_id: &str,
    accepted: bool,
) -> Option<DraftView> {
    if !accepted {
        return None;
    }
    let id = DraftId::from_str(draft_id).ok()?;
    let draft = session.client.compose_draft(id).ok().flatten()?;
    session.draft_view(&draft).ok()
}

#[tauri::command]
pub(crate) async fn send_draft(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    input: DraftInput,
) -> BridgeResult<SendResultView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let draft_id = input.id.clone();
    let conversation_id = input.conversation_id.clone();
    let result = send_draft_for_window(&state, window.label(), session.clone(), input).await;
    let accepted = result.as_ref().is_ok_and(|sent| sent.accepted);
    heads_runtime::send_settled(
        window.app_handle(),
        window.label(),
        &conversation_id,
        &session,
        accepted,
    );
    let cleared = blocking({
        let session = session.clone();
        move || {
            Ok(cleared_draft_after_send_for_conversation(
                &session,
                &draft_id,
                &conversation_id,
                accepted,
            ))
        }
    })
    .await
    .ok()
    .flatten();
    if let Some(cleared) = cleared {
        let session_current = session_is_current(&state, &session).await;
        emit_saved_draft(
            window.app_handle(),
            &state,
            &session,
            &Ok(cleared),
            session_current,
        );
    }
    result
}

/// Explicit copy of a stranded send. Nothing calls it automatically; the popover sends the route
/// the user chose. A composer window may only copy messages in its own conversation.
#[tauri::command]
pub(crate) async fn send_again(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    input: compose::SendAgainInput,
) -> BridgeResult<compose::SendAgainResultView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let conversation = if window.label() == tray::MAIN {
        None
    } else {
        let source = tray::composer_conversation(window.label()).ok_or_else(window_error)?;
        effective_composer_conversation(
            &state,
            window.label(),
            &session,
            Some(&source.to_string()),
        )?
    };
    let request_session = session.clone();
    let result =
        blocking(move || send_again_scoped(&request_session, &input, conversation)).await?;
    session.notify();
    Ok(result)
}

pub(crate) fn send_again_scoped(
    session: &Session,
    input: &compose::SendAgainInput,
    conversation: Option<ConversationId>,
) -> BridgeResult<compose::SendAgainResultView> {
    if let Some(conversation) = conversation {
        let message_id = MessageId::from_str(&input.message_id).map_err(|_| {
            BridgeError::new("invalid-request", "This message cannot be sent again.")
        })?;
        let belongs = session
            .client
            .messages_belong_to_conversation(conversation, &[message_id])
            .map_err(core_error)?;
        if !belongs {
            return Err(BridgeError::new(
                "window-context",
                "A composer window can only send again messages in its own conversation.",
            ));
        }
    }
    session.send_again(input)
}

#[tauri::command]
pub(crate) async fn cancel_send(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    message_id: String,
) -> BridgeResult<SendCancellationView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let message_id = MessageId::from_str(&message_id)
        .map_err(|_| BridgeError::new("invalid-message", "The message ID is invalid."))?;
    let conversation = if window.label() == tray::MAIN {
        None
    } else {
        let source = tray::composer_conversation(window.label()).ok_or_else(window_error)?;
        effective_composer_conversation(
            &state,
            window.label(),
            &session,
            Some(&source.to_string()),
        )?
    };
    let request_session = session.clone();
    let result = blocking(move || {
        request_send_cancellation_scoped(&request_session, message_id, conversation)
    })
    .await?;
    session.request_work();
    session.notify();
    Ok(SendCancellationView {
        state: match result.state {
            peppy_client_core::SendCancellationState::None => dto::SendCancellationStateDto::None,
            peppy_client_core::SendCancellationState::Requested => {
                dto::SendCancellationStateDto::Requested
            }
            peppy_client_core::SendCancellationState::Confirmed => {
                dto::SendCancellationStateDto::Confirmed
            }
            peppy_client_core::SendCancellationState::TooLate => {
                dto::SendCancellationStateDto::TooLate
            }
            peppy_client_core::SendCancellationState::Unknown => {
                dto::SendCancellationStateDto::Unknown
            }
        },
        can_cancel: result.can_request,
        requires_gateway_update: result.requires_gateway_update,
    })
}

pub(crate) fn request_send_cancellation_scoped(
    session: &Session,
    message_id: MessageId,
    conversation: Option<ConversationId>,
) -> BridgeResult<peppy_client_core::SendCancellationView> {
    if let Some(conversation) = conversation {
        let belongs = session
            .client
            .messages_belong_to_conversation(conversation, &[message_id])
            .map_err(core_error)?;
        if !belongs {
            return Err(BridgeError::new(
                "window-context",
                "A composer window can only cancel messages in its own conversation.",
            ));
        }
    }
    session
        .client
        .request_send_cancellation(message_id)
        .map_err(core_error)
}

#[tauri::command]
pub(crate) async fn react_to_message(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    message_id: String,
    emoji: Option<String>,
) -> BridgeResult<dto::ReactionSubmitView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let message_id = MessageId::from_str(&message_id)
        .map_err(|_| BridgeError::new("invalid-message", "The message ID is invalid."))?;
    let conversation = reaction_conversation_scope(&window, &state, &session)?;
    let submit_session = session.clone();
    let result =
        blocking(move || react_to_message_scoped(&submit_session, message_id, emoji, conversation))
            .await;
    if reaction_refused(&result) {
        heads_runtime::send_settled(
            window.app_handle(),
            window.label(),
            &conversation.map(|id| id.to_string()).unwrap_or_default(),
            &session,
            false,
        );
    }
    let result = result??;
    if result.accepted {
        session.request_work();
    }
    session.notify();
    Ok(result)
}

pub(crate) fn reaction_refused(
    result: &BridgeResult<BridgeResult<dto::ReactionSubmitView>>,
) -> bool {
    result
        .as_ref()
        .is_ok_and(|result| result.as_ref().map_or(true, |view| !view.accepted))
}

/// The conversation a reaction command may touch: `None` for the main window, the composer's own
/// conversation for a composer window (the same resolution `cancel_send` uses).
pub(crate) fn reaction_conversation_scope(
    window: &tauri::WebviewWindow,
    state: &AppState,
    session: &Arc<Session>,
) -> BridgeResult<Option<ConversationId>> {
    if window.label() == tray::MAIN {
        return Ok(None);
    }
    let source = tray::composer_conversation(window.label()).ok_or_else(window_error)?;
    effective_composer_conversation(state, window.label(), session, Some(&source.to_string()))
}

pub(crate) fn react_to_message_scoped(
    session: &Session,
    message_id: MessageId,
    emoji: Option<String>,
    conversation: Option<ConversationId>,
) -> BridgeResult<BridgeResult<dto::ReactionSubmitView>> {
    if let Some(conversation) = conversation {
        let belongs = session
            .client
            .messages_belong_to_conversation(conversation, &[message_id])
            .map_err(core_error)?;
        if !belongs {
            return Err(BridgeError::new(
                "window-context",
                "A composer window can only react to messages in its own conversation.",
            ));
        }
    }
    let (gateways, _) = session.gateways();
    Ok(dto::reactions::react(&session.client, message_id, emoji, &gateways).map_err(core_error))
}

#[tauri::command]
pub(crate) async fn dismiss_reaction_request(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    request_id: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let conversation = reaction_conversation_scope(&window, &state, &session)?;
    let dismiss_session = session.clone();
    blocking(move || dismiss_reaction_request_scoped(&dismiss_session, &request_id, conversation))
        .await?;
    session.notify();
    Ok(())
}

pub(crate) fn dismiss_reaction_request_scoped(
    session: &Session,
    request_id: &str,
    conversation: Option<ConversationId>,
) -> BridgeResult<()> {
    match dto::reactions::dismiss(&session.client, request_id, conversation).map_err(core_error)? {
        dto::reactions::DismissScope::Dismissed => Ok(()),
        dto::reactions::DismissScope::OutsideScope => Err(BridgeError::new(
            "window-context",
            "A composer window can only dismiss reaction requests in its own conversation.",
        )),
    }
}

#[cfg(test)]
mod reaction_command_tests {
    use super::*;

    #[test]
    fn only_core_reaction_failures_mark_the_head() {
        let view = |accepted| dto::ReactionSubmitView {
            accepted,
            request_id: None,
            route: None,
            reason: None,
        };
        assert!(!reaction_refused(&Ok(Ok(view(true)))));
        assert!(reaction_refused(&Ok(Ok(view(false)))));
        assert!(reaction_refused(&Ok(Err(BridgeError::new(
            "core", "error"
        )))));
        assert!(!reaction_refused(&Err(BridgeError::new(
            "window-context",
            "error"
        ))));
        assert!(!reaction_refused(&Err(BridgeError::new(
            "invalid-message",
            "error"
        ))));
    }

    #[test]
    fn reaction_session_guard_rejects_a_message_outside_the_composer_window() {
        let fixture = crate::tests::fixture();
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);

        let error = react_to_message_scoped(
            &session,
            MessageId::new(),
            Some("👍".into()),
            Some(ConversationId::new()),
        )
        .unwrap_err();

        assert_eq!(error.code, "window-context");
    }

    #[test]
    fn dismiss_refuses_a_request_outside_the_composer_conversation() {
        let fixture = crate::tests::fixture();
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);

        let error = dismiss_reaction_request_scoped(
            &session,
            &peppy_client_core::ReactionRequestId::new().to_string(),
            Some(ConversationId::new()),
        )
        .unwrap_err();

        assert_eq!(error.code, "window-context");
    }

    #[test]
    fn dismiss_from_the_main_window_reaches_core() {
        let fixture = crate::tests::fixture();
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);

        let error = dismiss_reaction_request_scoped(
            &session,
            &peppy_client_core::ReactionRequestId::new().to_string(),
            None,
        )
        .unwrap_err();

        assert_ne!(error.code, "window-context");
    }
}

#[cfg(test)]
mod cancellation_command_tests {
    use super::*;
    use peppy_client_core::DeviceId;

    #[test]
    fn send_again_session_guard_rejects_a_message_outside_the_composer_window() {
        let fixture = crate::tests::fixture();
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        let input = compose::SendAgainInput {
            message_id: MessageId::new().to_string(),
            gateway_id: DeviceId::new().to_string(),
            sim_id: "sim-1".into(),
        };

        let error = send_again_scoped(&session, &input, Some(ConversationId::new())).unwrap_err();

        assert_eq!(error.code, "window-context");
    }

    #[test]
    fn send_again_refuses_an_unknown_message_with_the_generic_code() {
        let fixture = crate::tests::fixture();
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        let input = compose::SendAgainInput {
            message_id: MessageId::new().to_string(),
            gateway_id: DeviceId::new().to_string(),
            sim_id: "sim-1".into(),
        };

        let error = send_again_scoped(&session, &input, None).unwrap_err();

        assert_eq!(error.code, "invalid-request");
    }

    #[test]
    fn cancellation_session_guard_rejects_a_message_outside_the_composer_window() {
        let fixture = crate::tests::fixture();
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);

        let error = request_send_cancellation_scoped(
            &session,
            MessageId::new(),
            Some(ConversationId::new()),
        )
        .unwrap_err();

        assert_eq!(error.code, "window-context");
    }

    #[test]
    fn cancellation_main_window_request_reaches_core() {
        let fixture = crate::tests::fixture();
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);

        let error = request_send_cancellation_scoped(&session, MessageId::new(), None).unwrap_err();

        assert_ne!(error.code, "window-context");
    }
}
