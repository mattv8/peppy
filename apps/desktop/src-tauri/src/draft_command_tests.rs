use crate::{
    cleared_draft_after_accepted_send, draft_event_target_labels_after_save,
    draft_view_with_conflict_attachments, load_state_for_window, resolve_draft_conflict_view,
    save_draft_for_window,
    secure_store::MemoryStore,
    send_draft_for_window, session_for_update_flush, session_is_current,
    tests::{fixture_at, gateway, input, open, queued_since, routed, Fixture, PHRASE},
    upload_public_copy, AppState, BridgeError, PreparedPublicCopy,
};
use axum::{
    extract::{Path as AxumPath, State as AxumState},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use peppy_client_core::{DraftPushOutcome, IncomingSms};
use serde_json::json;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::time::{sleep, Duration};

#[tokio::test]
async fn end_compose_intent_window_scope_rejects_foreign_and_return_without_rescoping() {
    use peppy_desktop_api::compose::{BeginComposeIntentInput, EndComposeIntentInput};
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let own = incoming(&session, "+15555550100", "own");
    let foreign = incoming(&session, "+15555550101", "foreign");
    let draft = session
        .begin_compose_intent(&BeginComposeIntentInput {
            conversation_id: own.clone(),
            recipient_ids: vec!["+15555550100".into()],
        })
        .unwrap();
    let state = state(&fixture);
    let window = label(&own);
    let request = |conversation: &str, return_to: Option<String>| EndComposeIntentInput {
        id: draft.id.clone(),
        conversation_id: conversation.into(),
        expected_revision: draft.revision.clone(),
        return_to_conversation_id: return_to,
    };
    for input in [
        request(&foreign, None),
        request(&own, Some(foreign.clone())),
    ] {
        assert_eq!(
            crate::end_compose_intent_for_window(&state, &window, session.clone(), input, &[])
                .await
                .unwrap_err()
                .code,
            "window-context"
        );
    }
    assert!(state.composer_scopes.lock().unwrap().is_empty());
    assert!(session
        .client
        .compose_draft_is_new(draft.id.parse().unwrap())
        .unwrap());
    let result = crate::end_compose_intent_for_window(
        &state,
        &window,
        session.clone(),
        request(&own, None),
        &[],
    )
    .await
    .unwrap();
    assert_eq!(result.conversation_id, own);
    assert!(!session
        .client
        .compose_draft_is_new(draft.id.parse().unwrap())
        .unwrap());
}

#[tokio::test]
async fn end_compose_intent_rejects_foreign_moved_draft_without_rescoping() {
    use peppy_desktop_api::compose::EndComposeIntentInput;
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let target = incoming(&session, "+15555550100", "history");
    let old = session.client.recipientless_compose_draft().unwrap();
    let moved = session
        .save_draft(&input(
            &old.draft_id.to_string(),
            &old.conversation_id.to_string(),
            "foreign",
            &["+15555550100"],
            "0",
        ))
        .unwrap();
    assert_eq!(moved.conversation_id, target);
    let own = session.client.recipientless_compose_draft().unwrap();
    let window = label(&own.conversation_id.to_string());
    let state = state(&fixture);
    let error = crate::end_compose_intent_for_window(
        &state,
        &window,
        session.clone(),
        EndComposeIntentInput {
            id: old.draft_id.to_string(),
            conversation_id: own.conversation_id.to_string(),
            expected_revision: "0".into(),
            return_to_conversation_id: None,
        },
        &[],
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "invalid-draft");
    assert!(state.composer_scopes.lock().unwrap().is_empty());
    assert_eq!(
        session
            .client
            .compose_draft(moved.id.parse().unwrap())
            .unwrap()
            .unwrap()
            .text,
        "foreign"
    );
}

#[tokio::test]
async fn scoped_composer_cannot_learn_foreign_destination_of_its_own_old_draft() {
    use peppy_desktop_api::compose::EndComposeIntentInput;
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let target = incoming(&session, "+15555550100", "history");
    let old = session.client.recipientless_compose_draft().unwrap();
    let source = old.conversation_id.to_string();
    let moved = session
        .save_draft(&input(
            &old.draft_id.to_string(),
            &source,
            "foreign",
            &["+15555550100"],
            "0",
        ))
        .unwrap();
    assert_eq!(moved.conversation_id, target);
    let state = state(&fixture);
    let request = || EndComposeIntentInput {
        id: old.draft_id.to_string(),
        conversation_id: source.clone(),
        expected_revision: "0".into(),
        return_to_conversation_id: None,
    };

    let scoped = crate::end_compose_intent_for_window(
        &state,
        &label(&source),
        session.clone(),
        request(),
        &[],
    )
    .await
    .unwrap_err();
    assert_eq!(scoped.code, "invalid-draft");
    assert_eq!(scoped.conversation_id, None);
    assert_eq!(scoped.draft_id, None);
    assert_eq!(scoped.current_revision, None);
    assert!(state.composer_scopes.lock().unwrap().is_empty());

    let main = crate::end_compose_intent_for_window(
        &state,
        crate::tray::MAIN,
        session.clone(),
        request(),
        &[],
    )
    .await
    .unwrap_err();
    assert_eq!(main.code, "draft-moved");
    assert_eq!(main.conversation_id, Some(target.clone()));
    assert_eq!(main.draft_id, Some(moved.id.clone()));
    assert!(main.current_revision.is_some());
    assert!(state.composer_scopes.lock().unwrap().is_empty());
    assert_eq!(
        session
            .client
            .compose_draft(moved.id.parse().unwrap())
            .unwrap()
            .unwrap()
            .text,
        "foreign"
    );
}

#[tokio::test]
async fn returned_source_composer_loses_scope_before_its_window_closes() {
    use peppy_desktop_api::compose::{BeginComposeIntentInput, EndComposeIntentInput};
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let origin = incoming(&session, "+15555550100", "history");
    let started = session
        .begin_compose_intent(&BeginComposeIntentInput {
            conversation_id: origin.clone(),
            recipient_ids: vec!["+15555550100".into()],
        })
        .unwrap();
    let moved = session
        .save_draft(&input(
            &started.id,
            &origin,
            "return me",
            &["+15555550100", "+15555550101"],
            &started.revision,
        ))
        .unwrap();
    let fork = moved.conversation_id.clone();
    let source_label = label(&fork);
    let state = state(&fixture);
    let returned = crate::end_compose_intent_for_window(
        &state,
        crate::tray::MAIN,
        session.clone(),
        EndComposeIntentInput {
            id: moved.id.clone(),
            conversation_id: fork.clone(),
            expected_revision: moved.revision.clone(),
            return_to_conversation_id: Some(origin.clone()),
        },
        std::slice::from_ref(&source_label),
    )
    .await
    .unwrap();
    assert_eq!(returned.conversation_id, origin);

    // The source window is still open: no close has been acknowledged.
    let refused = match load_state_for_window(
        &state,
        &source_label,
        session.clone(),
        Some(fork.clone()),
        None,
        None,
        Default::default(),
    )
    .await
    {
        Err(error) => error,
        Ok(_) => panic!("returned source window must not load the origin"),
    };
    assert_eq!(refused.code, "window-context");
    assert!(state
        .composer_scopes
        .lock()
        .unwrap()
        .get(&source_label)
        .is_none());
    for conversation in [&fork, &origin] {
        assert!(crate::effective_composer_conversation(
            &state,
            &source_label,
            &session,
            Some(conversation),
        )
        .is_err());
    }
    let scoped_end = crate::end_compose_intent_for_window(
        &state,
        &source_label,
        session.clone(),
        EndComposeIntentInput {
            id: returned.id.clone(),
            conversation_id: fork.clone(),
            expected_revision: returned.revision.clone(),
            return_to_conversation_id: None,
        },
        &[],
    )
    .await
    .unwrap_err();
    assert_eq!(scoped_end.code, "window-context");
    let scoped_save = save_draft_for_window(
        &state,
        &source_label,
        session.clone(),
        input(
            &returned.id,
            &origin,
            "scoped write",
            &["+15555550100"],
            &returned.revision,
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(scoped_save.code, "window-context");
    assert_eq!(
        session
            .client
            .compose_draft(returned.id.parse().unwrap())
            .unwrap()
            .unwrap()
            .text,
        "return me"
    );

    // Main keeps following the persisted redirect, and the origin's own composer is unaffected.
    let (main, _) = load_state_for_window(
        &state,
        crate::tray::MAIN,
        session.clone(),
        Some(fork.clone()),
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        main.active_conversation_id.as_deref(),
        Some(origin.as_str())
    );
    let (origin_composer, _) = load_state_for_window(
        &state,
        &label(&origin),
        session.clone(),
        Some(origin.clone()),
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        origin_composer.active_conversation_id.as_deref(),
        Some(origin.as_str())
    );
}

/// Composer `O` (conversation with history) followed its own recipient change to history-less fork
/// `B`, so its label still names `O` while its effective conversation is `B`. Returns (`O`, `B`, the
/// origin `O` to return to, the moved draft).
async fn own_moved_composer(
    state: &AppState,
    session: &Arc<crate::session::Session>,
) -> (String, String, String, crate::DraftView) {
    let origin = incoming(session, "+15555550100", "history");
    let started = session
        .begin_compose_intent(&peppy_desktop_api::compose::BeginComposeIntentInput {
            conversation_id: origin.clone(),
            recipient_ids: vec!["+15555550100".into()],
        })
        .unwrap();
    let moved = save_draft_for_window(
        state,
        &label(&origin),
        session.clone(),
        input(
            &started.id,
            &origin,
            "moved",
            &["+15555550100", "+15555550101"],
            &started.revision,
        ),
    )
    .await
    .unwrap();
    let fork = moved.conversation_id.clone();
    assert_ne!(fork, origin);
    (origin.clone(), fork, origin, moved)
}

fn assert_window_refused<T>(result: crate::error::BridgeResult<T>) {
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("revoked window must be refused"),
    };
    assert_eq!(error.code, "window-context");
    assert_eq!(error.conversation_id, None);
    assert_eq!(error.draft_id, None);
    assert_eq!(error.current_revision, None);
}

fn return_input(
    moved: &crate::DraftView,
    conversation: &str,
    return_to: String,
) -> peppy_desktop_api::compose::EndComposeIntentInput {
    peppy_desktop_api::compose::EndComposeIntentInput {
        id: moved.id.clone(),
        conversation_id: conversation.into(),
        expected_revision: moved.revision.clone(),
        return_to_conversation_id: Some(return_to),
    }
}

#[tokio::test]
async fn return_revokes_composer_that_followed_its_own_move_to_the_fork() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let state = state(&fixture);
    let (a, b, origin, moved) = own_moved_composer(&state, &session).await;
    let (label_a, label_b) = (label(&a), label(&b));
    let windows = [label_a.clone(), label_b.clone()];
    let returned = crate::end_compose_intent_for_window(
        &state,
        crate::tray::MAIN,
        session.clone(),
        return_input(&moved, &b, origin.clone()),
        &windows,
    )
    .await
    .unwrap();
    assert_eq!(returned.conversation_id, origin);
    assert!(crate::is_revoked_window(&state, &label_a));
    assert!(crate::is_revoked_window(&state, &label_b));

    assert_window_refused(
        load_state_for_window(
            &state,
            &label_a,
            session.clone(),
            Some(b.clone()),
            None,
            None,
            Default::default(),
        )
        .await,
    );
    let save = input(
        &moved.id,
        &b,
        "after",
        &["+15555550100", "+15555550101"],
        &moved.revision,
    );
    assert_window_refused(save_draft_for_window(&state, &label_a, session.clone(), save).await);
    let send = input(
        &moved.id,
        &b,
        "after",
        &["+15555550100", "+15555550101"],
        &moved.revision,
    );
    assert_window_refused(send_draft_for_window(&state, &label_a, session.clone(), send).await);
    let effective = state
        .composer_scopes
        .lock()
        .unwrap()
        .get(&label_a)
        .map(|scope| scope.conversation);
    assert_eq!(
        effective,
        Some(b.parse::<peppy_client_core::ConversationId>().unwrap())
    );
}

#[tokio::test]
async fn in_flight_scoped_snapshot_and_save_get_nothing_after_revocation() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let state = state(&fixture);
    let (a, b, origin, moved) = own_moved_composer(&state, &session).await;
    let label_a = label(&a);
    // Admitted and read before the return commits.
    let (snapshot, deferred) = load_state_for_window(
        &state,
        &label_a,
        session.clone(),
        Some(a.clone()),
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();
    crate::revoke_windows(&state, std::slice::from_ref(&label_a));

    assert_window_refused(crate::fence_snapshot(
        &state,
        &label_a,
        Ok((snapshot, deferred)),
    ));
    let moved_error = BridgeError::new("draft-moved", "The draft moved to another conversation.")
        .with_draft_identity(
            moved.id.parse::<peppy_client_core::DraftId>().unwrap(),
            origin.parse::<peppy_client_core::ConversationId>().unwrap(),
            7,
        );
    assert_window_refused(crate::fence_composer_result::<()>(
        &state,
        &label_a,
        Err(moved_error.clone()),
    ));
    // A window that is not revoked keeps the move details, as before.
    let unrevoked = crate::fence_composer_result::<()>(&state, &label(&b), Err(moved_error));
    assert_eq!(unrevoked.unwrap_err().conversation_id, Some(origin.clone()));

    // A move that completes after revocation installs nothing.
    crate::remember_composer_target(&state, &label_a, &session, &origin);
    assert_eq!(
        state
            .composer_scopes
            .lock()
            .unwrap()
            .get(&label_a)
            .map(|scope| scope.conversation),
        Some(b.parse::<peppy_client_core::ConversationId>().unwrap())
    );
}

#[tokio::test]
async fn failed_return_revokes_nobody_and_a_moved_composer_keeps_working() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let state = state(&fixture);
    let (a, b, _origin, moved) = own_moved_composer(&state, &session).await;
    let (label_a, label_b) = (label(&a), label(&b));
    // The origin has no history, so core refuses the return.
    let refused = crate::end_compose_intent_for_window(
        &state,
        crate::tray::MAIN,
        session.clone(),
        return_input(
            &moved,
            &b,
            peppy_client_core::ConversationId::new().to_string(),
        ),
        &[label_a.clone(), label_b.clone()],
    )
    .await;
    assert!(refused.is_err());
    assert!(!crate::is_revoked_window(&state, &label_a));
    assert!(!crate::is_revoked_window(&state, &label_b));

    load_state_for_window(
        &state,
        &label_a,
        session.clone(),
        Some(b.clone()),
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();
    let save = input(
        &moved.id,
        &b,
        "still working",
        &["+15555550100", "+15555550101"],
        &moved.revision,
    );
    save_draft_for_window(&state, &label_a, session, save)
        .await
        .unwrap();
}

/// Runs a refused return and a good return on the same source, in the given order. Returns whether
/// the refused one failed, the good one succeeded, and both windows ended revoked.
async fn overlapping_return_outcome(bad_first: bool) -> (bool, bool, bool) {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let state = state(&fixture);
    let (a, b, origin, moved) = own_moved_composer(&state, &session).await;
    let windows = [label(&a), label(&b)];
    let bad = crate::end_compose_intent_for_window(
        &state,
        crate::tray::MAIN,
        session.clone(),
        return_input(
            &moved,
            &b,
            peppy_client_core::ConversationId::new().to_string(),
        ),
        &windows,
    );
    let good = crate::end_compose_intent_for_window(
        &state,
        crate::tray::MAIN,
        session.clone(),
        return_input(&moved, &b, origin.clone()),
        &windows,
    );
    let (bad_result, good_result) = if bad_first {
        tokio::join!(bad, good)
    } else {
        let (good_result, bad_result) = tokio::join!(good, bad);
        (bad_result, good_result)
    };
    (
        bad_result.is_err(),
        good_result.is_ok(),
        windows
            .iter()
            .all(|window| crate::is_revoked_window(&state, window)),
    )
}

#[tokio::test]
async fn overlapping_returns_revoke_windows_when_the_refused_one_runs_first() {
    assert_eq!(overlapping_return_outcome(true).await, (true, true, true));
}

#[tokio::test]
async fn overlapping_returns_revoke_windows_when_the_good_one_runs_first() {
    assert_eq!(overlapping_return_outcome(false).await, (true, true, true));
}

#[tokio::test]
async fn destroyed_revoked_window_label_composes_normally_again() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let state = state(&fixture);
    let (a, b, origin, moved) = own_moved_composer(&state, &session).await;
    let label_a = label(&a);
    crate::end_compose_intent_for_window(
        &state,
        crate::tray::MAIN,
        session.clone(),
        return_input(&moved, &b, origin),
        &[label_a.clone(), label(&b)],
    )
    .await
    .unwrap();
    assert!(crate::is_revoked_window(&state, &label_a));

    // What the window-destroyed hook does for the label.
    crate::forget_window_revocation(&state, &label_a);
    state.composer_scopes.lock().unwrap().remove(&label_a);
    assert!(load_state_for_window(
        &state,
        &label_a,
        session,
        Some(a),
        None,
        None,
        Default::default(),
    )
    .await
    .is_ok());
}

#[tokio::test]
async fn end_compose_intent_main_return_targets_destination_and_closes_source() {
    use peppy_desktop_api::compose::{BeginComposeIntentInput, EndComposeIntentInput};
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let origin = incoming(&session, "+15555550100", "history");
    let started = session
        .begin_compose_intent(&BeginComposeIntentInput {
            conversation_id: origin.clone(),
            recipient_ids: vec!["+15555550100".into()],
        })
        .unwrap();
    let moved = session
        .save_draft(&input(
            &started.id,
            &origin,
            "return me",
            &["+15555550100", "+15555550101"],
            &started.revision,
        ))
        .unwrap();
    assert_ne!(moved.conversation_id, origin);
    let state = state(&fixture);
    let source_label = label(&moved.conversation_id);
    let destination_label = label(&origin);
    let result = crate::end_compose_intent_for_window(
        &state,
        "main",
        session.clone(),
        EndComposeIntentInput {
            id: moved.id.clone(),
            conversation_id: moved.conversation_id.clone(),
            expected_revision: moved.revision.clone(),
            return_to_conversation_id: Some(origin.clone()),
        },
        &[],
    )
    .await;
    assert_eq!(result.as_ref().unwrap().conversation_id, origin);
    assert_eq!(
        draft_event_target_labels_after_save(
            &state,
            &session,
            &result,
            false,
            true,
            ["main", source_label.as_str(), destination_label.as_str()]
        ),
        vec!["main", destination_label.as_str()]
    );
    assert_eq!(
        crate::deleted_composer_labels(
            &state,
            &moved.conversation_id,
            [source_label.as_str(), destination_label.as_str()]
        ),
        vec![source_label]
    );
}

#[test]
fn preflight_failure_is_not_recorded_after_dispatch() {
    let guard = crate::diagnostics::start_capture();
    crate::record_preflight_failure(
        7,
        false,
        &BridgeError::new("server-unavailable", "transient"),
    );
    crate::record_preflight_failure(
        8,
        true,
        &BridgeError::new("draft-send-unconfirmed", "unconfirmed"),
    );
    let records = crate::diagnostics::finish_capture(guard);
    let pairs: Vec<_> = records
        .iter()
        .filter(|(event, _)| *event == 37)
        .map(|(_, fields)| {
            let stage = fields.iter().find(|(field, _)| *field == 74).unwrap().1;
            let reason = fields.iter().find(|(field, _)| *field == 29).unwrap().1;
            (stage, reason)
        })
        .collect();
    assert_eq!(pairs, vec![(1, 24)]);
}

#[tokio::test]
async fn accepted_post_with_local_queue_failure_recovers_same_command() {
    use crate::diagnostics::drafts::{Reason, Stage};
    let client_slot = Arc::new(std::sync::Mutex::new(None::<peppy_client_core::Client>));
    let server_slot = client_slot.clone();
    let (origin, seen) = crate::contacts::tests::mock_server(move |method, path, body| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (
                200,
                put_response(false, false, path.rsplit('/').next().unwrap()),
            );
        }
        if method == "POST" && path.ends_with("/send") {
            let client = server_slot.lock().unwrap().take().unwrap();
            assert!(std::thread::spawn(move || {
                let _guard = client.hold_store_lock_for_test().unwrap();
                panic!("injected local store failure");
            })
            .join()
            .is_err());
            let command =
                serde_json::from_str::<serde_json::Value>(body).unwrap()["command_id"].clone();
            return (
                200,
                json!({"command_id": command, "duplicate": false}).to_string(),
            );
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    *client_slot.lock().unwrap() = Some(session.client.clone());
    let capture = crate::diagnostics::start_capture();
    let error = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session.clone(),
        pending_send_input(&target, &pending, &gateway),
    )
    .await
    .unwrap_err();
    let records = crate::diagnostics::finish_capture(capture);
    assert_eq!(error.code, "draft-send-unconfirmed");
    let pairs: Vec<_> = records
        .iter()
        .filter(|(event, _)| *event == 37)
        .map(|(_, fields)| {
            (
                fields.iter().find(|(id, _)| *id == 74).unwrap().1,
                fields.iter().find(|(id, _)| *id == 29).unwrap().1,
            )
        })
        .collect();
    assert!(pairs.contains(&(Stage::Post as i64, Reason::Accepted as i64)));
    assert!(pairs.contains(&(Stage::Queue as i64, Reason::Failed as i64)));
    assert!(pairs.contains(&(Stage::Preflight as i64, Reason::Ready as i64)));
    assert_eq!(
        pairs
            .iter()
            .filter(|(stage, _)| *stage == Stage::Preflight as i64)
            .count(),
        2
    );
    let requests = seen.lock().unwrap();
    let posts: Vec<_> = requests
        .iter()
        .filter(|r| r.path.ends_with("/send"))
        .collect();
    assert_eq!(posts.len(), 1);
    let command_id = serde_json::from_str::<serde_json::Value>(&posts[0].body).unwrap()
        ["command_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    drop(requests);
    drop(session);
    let reopened = open(&fixture, &fixture.binding, &[]);
    unlock(&reopened, &fixture);
    let before = reopened.client.pending_outbox().unwrap();
    let summary = reopened
        .client
        .apply_draft_changes_with_summary(
            vec![peppy_client_core::RemoteDraftChange::Terminal {
                draft_id: pending.id.parse().unwrap(),
                reason: peppy_client_core::DraftTerminalReasonCore::Sent,
                command_id: Some(command_id),
            }],
            "1",
        )
        .unwrap();
    assert_eq!(summary.recovered_sends, 1);
    assert!(summary.recovery_error.is_none());
    let outbox = reopened.client.pending_outbox().unwrap();
    reopened.client.apply_draft_changes(vec![], "2").unwrap();
    assert_eq!(reopened.client.pending_outbox().unwrap(), outbox);
    assert_eq!(outbox.len(), before.len() + 1);
}

fn unlock(session: &crate::session::Session, fixture: &Fixture) {
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
}

pub(super) fn state(fixture: &Fixture) -> AppState {
    AppState::new(
        fixture.dir.path().to_path_buf(),
        Arc::new(MemoryStore::default()),
        Arc::new(|| {}),
    )
}

pub(super) fn label(conversation: &str) -> String {
    format!("composer-{conversation}")
}

fn incoming(session: &crate::session::Session, sender: &str, body: &str) -> String {
    session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: sender.into(),
            body: body.into(),
            provider_message_id: Some(uuid::Uuid::new_v4().to_string()),
            imported: false,
        })
        .unwrap()
        .conversation_id
        .to_string()
}

#[tokio::test]
async fn update_flush_rejects_a_cancelled_retained_session() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let state = state(&fixture);
    *state.session.lock().await = Some(session.clone());

    let active = session_for_update_flush(&state).await.unwrap();
    assert!(Arc::ptr_eq(&active, &session));
    assert!(session_is_current(&state, &session).await);

    session.cancel.cancel();

    assert!(!session_is_current(&state, &session).await);
    let error = match session_for_update_flush(&state).await {
        Ok(_) => panic!("a cancelled retained session must not accept an update flush"),
        Err(error) => error,
    };
    assert_eq!(error.code, BridgeError::no_session().code);
}

#[tokio::test]
async fn main_load_for_window_preserves_requested_second_conversation() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    incoming(&session, "+15555550100", "first");
    let second = incoming(&session, "+15555550101", "second");
    session
        .save_draft(&input("", &second, "second draft", &[], "0"))
        .unwrap();

    let (snapshot, _) = load_state_for_window(
        &state(&fixture),
        crate::tray::MAIN,
        session,
        Some(second.clone()),
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();

    assert_eq!(
        snapshot.active_conversation_id.as_deref(),
        Some(second.as_str())
    );
    assert_eq!(snapshot.draft.unwrap().text, "second draft");
    assert_eq!(
        snapshot
            .conversations
            .iter()
            .find(|conversation| conversation.id == second)
            .unwrap()
            .messages[0]
            .body,
        "second"
    );
}

#[tokio::test]
async fn merged_source_loads_survivor_for_main_and_its_composer_only() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let first = peppy_client_core::ConversationId::new();
    let second = peppy_client_core::ConversationId::new();
    for (id, body) in [(first, "first"), (second, "second")] {
        session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: Some(id),
                sender_address: "+14155552671".into(),
                body: body.into(),
                provider_message_id: Some(uuid::Uuid::new_v4().to_string()),
                imported: false,
            })
            .unwrap();
    }
    for _ in 0..1000 {
        if !session.client.converge_conversations(16).unwrap() {
            break;
        }
    }
    let (source, target) = if first.to_string() < second.to_string() {
        (second, first)
    } else {
        (first, second)
    };
    let source = source.to_string();
    let target = target.to_string();
    let state = state(&fixture);
    for window in [crate::tray::MAIN.to_string(), label(&source)] {
        let (snapshot, _) = load_state_for_window(
            &state,
            &window,
            session.clone(),
            Some(source.clone()),
            None,
            None,
            Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            snapshot.active_conversation_id.as_deref(),
            Some(target.as_str())
        );
        let wire = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(
            wire["requestedRedirect"],
            json!({ "from": source, "to": target })
        );
        let redirect = snapshot.requested_redirect.unwrap();
        assert_eq!(
            (redirect.from, redirect.to),
            (source.clone(), target.clone())
        );
        assert_eq!(
            snapshot
                .conversations
                .iter()
                .find(|c| c.id == target)
                .unwrap()
                .messages
                .len(),
            2
        );
    }
    let foreign = uuid::Uuid::new_v4().to_string();
    assert!(load_state_for_window(
        &state,
        &label(&source),
        session,
        Some(foreign),
        None,
        None,
        Default::default()
    )
    .await
    .is_err());
}

#[tokio::test]
async fn blank_recovery_create_works_without_old_history_and_never_overwrites_an_occupied_draft() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);

    let created = session
        .save_draft(&input("", "", "recovered", &["+15555550100"], "0"))
        .unwrap();
    assert_eq!(created.text, "recovered");
    assert!(!created.conversation_id.is_empty());

    let occupied = session
        .save_draft(&input("", "", "must not overwrite", &["+15555550100"], "0"))
        .unwrap_err();
    assert_eq!(occupied.code, "draft-moved");
    let preserved = session
        .client
        .compose_draft(created.id.parse().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(preserved.text, "recovered");
}

#[tokio::test]
async fn composer_blank_recovery_rebinds_after_a_deleted_draft_without_history() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let old = session.client.recipientless_compose_draft().unwrap();
    let old_conversation = old.conversation_id.to_string();
    session
        .client
        .discard_compose_draft(old.draft_id, old.revision)
        .unwrap();
    let state = state(&fixture);
    let window = label(&old_conversation);

    let recovered = save_draft_for_window(
        &state,
        &window,
        session.clone(),
        input("", "", "recovered", &["+15555550100"], "0"),
    )
    .await
    .unwrap();
    assert_ne!(recovered.conversation_id, old_conversation);
    assert_eq!(recovered.text, "recovered");
    assert_eq!(recovered.recipient_ids, ["+15555550100"]);

    let saved = save_draft_for_window(
        &state,
        &window,
        session.clone(),
        input(
            &recovered.id,
            &recovered.conversation_id,
            "saved again",
            &["+15555550100"],
            &recovered.revision,
        ),
    )
    .await
    .unwrap();
    assert_eq!(saved.text, "saved again");
    let (snapshot, _) = load_state_for_window(
        &state,
        &window,
        session,
        Some(recovered.conversation_id.clone()),
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        snapshot.active_conversation_id.as_deref(),
        Some(recovered.conversation_id.as_str())
    );
}

#[tokio::test]
async fn composer_blank_recovery_rejects_an_occupied_bound_conversation() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let draft = session.client.recipientless_compose_draft().unwrap();
    let conversation = draft.conversation_id.to_string();
    let window = label(&conversation);
    let state = state(&fixture);
    session
        .save_draft(&input(
            &draft.draft_id.to_string(),
            &conversation,
            "keep this",
            &[],
            &draft.revision.to_string(),
        ))
        .unwrap();

    let error = save_draft_for_window(
        &state,
        &window,
        session.clone(),
        input("", "", "must not overwrite", &["+15555550100"], "0"),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "window-context");
    let preserved = session
        .client
        .compose_draft(draft.draft_id)
        .unwrap()
        .unwrap();
    assert_eq!(preserved.text, "keep this");
}

#[tokio::test]
async fn composer_blank_recovery_cannot_target_another_conversation() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let source = session.client.recipientless_compose_draft().unwrap();
    let other = incoming(&session, "+15555550100", "history");

    let error = save_draft_for_window(
        &state(&fixture),
        &label(&source.conversation_id.to_string()),
        session,
        input("", &other, "forged", &["+15555550100"], "0"),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "window-context");
}

#[tokio::test]
async fn composer_blank_recovery_rejects_a_bound_history_conversation_without_a_draft() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let bound = incoming(&session, "+15555550100", "bound history");
    let other = incoming(&session, "+15555550101", "other history");

    let error = save_draft_for_window(
        &state(&fixture),
        &label(&bound),
        session.clone(),
        input("", "", "forged", &["+15555550101"], "0"),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "window-context");
    assert!(session.client.compose_drafts().unwrap().is_empty());
    assert_eq!(
        session
            .client
            .latest_message(bound.parse().unwrap())
            .unwrap()
            .unwrap()
            .payload
            .body,
        "bound history"
    );
    assert_eq!(
        session
            .client
            .latest_message(other.parse().unwrap())
            .unwrap()
            .unwrap()
            .payload
            .body,
        "other history"
    );
}

#[tokio::test]
async fn composer_save_move_updates_scope_for_next_load_and_save() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let target = incoming(&session, "+15555550100", "history");
    let source = session.client.recipientless_compose_draft().unwrap();
    let source_id = source.conversation_id.to_string();
    let window = label(&source_id);
    let state = state(&fixture);

    let moved = save_draft_for_window(
        &state,
        &window,
        session.clone(),
        input(
            &source.draft_id.to_string(),
            &source_id,
            "draft",
            &["+15555550100"],
            "0",
        ),
    )
    .await
    .unwrap();
    assert_eq!(moved.conversation_id, target);

    let (snapshot, _) = load_state_for_window(
        &state,
        &window,
        session.clone(),
        Some(target.clone()),
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        snapshot.active_conversation_id.as_deref(),
        Some(target.as_str())
    );
    let retry = save_draft_for_window(
        &state,
        &window,
        session.clone(),
        input(
            &source.draft_id.to_string(),
            &source_id,
            "old-source retry",
            &["+15555550100"],
            &moved.revision,
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(retry.code, "draft-moved");
    assert!(state.composer_scopes.lock().unwrap().contains_key(&window));
    let saved = save_draft_for_window(
        &state,
        &window,
        session,
        input(
            &moved.id,
            &target,
            "updated",
            &["+15555550100"],
            &moved.revision,
        ),
    )
    .await
    .unwrap();
    assert_eq!(saved.conversation_id, target);
}

#[tokio::test]
async fn foreign_old_draft_is_rejected_by_save_and_send_without_scope_change() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = uuid::Uuid::new_v4().to_string();
    session.set_status(|status| {
        status.gateways = vec![gateway(&gateway_id, true, true)];
        status.gateways_known = true;
    });
    let target = incoming(&session, "+15555550100", "history");
    let old = session.client.recipientless_compose_draft().unwrap();
    let moved = session
        .save_draft(&input(
            &old.draft_id.to_string(),
            &old.conversation_id.to_string(),
            "foreign",
            &["+15555550100"],
            "0",
        ))
        .unwrap();
    assert_eq!(moved.conversation_id, target);
    let own = session.client.recipientless_compose_draft().unwrap();
    let own_id = own.conversation_id.to_string();
    let window = label(&own_id);
    let state = state(&fixture);
    assert_eq!(
        save_draft_for_window(
            &state,
            &window,
            session.clone(),
            input(&old.draft_id.to_string(), &own_id, "forged", &[], "0"),
        )
        .await
        .unwrap_err()
        .code,
        "invalid-draft"
    );
    assert_eq!(
        send_draft_for_window(
            &state,
            &window,
            session,
            routed(
                input(&old.draft_id.to_string(), &own_id, "forged", &[], "0"),
                &gateway_id,
                "sim-1",
            ),
        )
        .await
        .unwrap_err()
        .code,
        "invalid-draft"
    );
    assert!(!state.composer_scopes.lock().unwrap().contains_key(&window));
}

#[tokio::test]
async fn composer_cannot_observe_foreign_terminal_status() {
    let (origin, seen) = crate::contacts::tests::mock_server(|_, _, _| (404, "{}".into())).await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway = known_gateway(&session);
    let (target, _, foreign) = synced_pending_draft(&session);
    let other = incoming(&session, "+15555550199", "other");
    let draft_id = foreign.id.parse().unwrap();
    let state = state(&fixture);
    let mut intact = pending_send_input(&target, &foreign, &gateway);
    intact.conversation_id = other.clone();
    let intact_error = send_draft_for_window(&state, &label(&other), session.clone(), intact)
        .await
        .unwrap_err();
    session
        .client
        .record_draft_push(
            draft_id,
            uuid::Uuid::new_v4(),
            peppy_client_core::DraftPushOutcome::Terminated(
                peppy_client_core::DraftTerminalReasonCore::Discarded,
            ),
        )
        .unwrap();
    let mut input = pending_send_input(&target, &foreign, &gateway);
    input.conversation_id = other.clone();
    let foreign_error = send_draft_for_window(&state, &label(&other), session.clone(), input)
        .await
        .unwrap_err();
    let mut unknown = pending_send_input(&target, &foreign, &gateway);
    unknown.conversation_id = other.clone();
    unknown.id = uuid::Uuid::new_v4().to_string();
    let unknown_error = send_draft_for_window(&state, &label(&other), session, unknown)
        .await
        .unwrap_err();
    assert_eq!(foreign_error.code, unknown_error.code);
    assert!(!matches!(
        intact_error.code,
        "draft-sent" | "draft-discarded" | "draft-expired"
    ));
    assert!(!seen
        .lock()
        .unwrap()
        .iter()
        .any(|request| request.method == "POST"));
}

#[tokio::test]
async fn deleted_draft_is_not_found_by_save_and_send_without_scope_change() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = uuid::Uuid::new_v4().to_string();
    session.set_status(|status| {
        status.gateways = vec![gateway(&gateway_id, true, true)];
        status.gateways_known = true;
    });
    let draft = session.client.recipientless_compose_draft().unwrap();
    let draft_id = draft.draft_id.to_string();
    let conversation_id = draft.conversation_id.to_string();
    session
        .client
        .discard_compose_draft(draft.draft_id, draft.revision)
        .unwrap();
    let before = session.client.pending_outbox().unwrap();
    let window = label(&conversation_id);
    let state = state(&fixture);

    assert_eq!(
        save_draft_for_window(
            &state,
            &window,
            session.clone(),
            input(&draft_id, &conversation_id, "retired", &[], "0"),
        )
        .await
        .unwrap_err()
        .code,
        "not-found"
    );
    assert_eq!(
        send_draft_for_window(
            &state,
            &window,
            session.clone(),
            routed(
                input(&draft_id, &conversation_id, "retired", &[], "0"),
                &gateway_id,
                "sim-1",
            ),
        )
        .await
        .unwrap_err()
        .code,
        "not-found"
    );
    assert!(!state.composer_scopes.lock().unwrap().contains_key(&window));
    assert!(queued_since(&session.client, &before).is_empty());
}

#[tokio::test]
async fn unknown_composer_load_never_falls_back_to_known_conversation() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let known = incoming(&session, "+15555550100", "known");
    let deleted = uuid::Uuid::new_v4().to_string();

    let result = load_state_for_window(
        &state(&fixture),
        &label(&deleted),
        session,
        Some(deleted),
        None,
        None,
        Default::default(),
    )
    .await;
    let error = match result {
        Ok(_) => panic!("unknown composer load must not select another conversation"),
        Err(error) => error,
    };
    assert_eq!(error.code, "not-found");
    assert_ne!(error.conversation_id.as_deref(), Some(known.as_str()));
}

#[tokio::test]
async fn normal_autosave_for_window_does_not_notify_or_create_or_move() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let notifications = Arc::new(AtomicUsize::new(0));
    let notifier = {
        let notifications = notifications.clone();
        Arc::new(move || {
            notifications.fetch_add(1, Ordering::Relaxed);
        })
    };
    let session = Arc::new(
        crate::session::open_session(
            fixture.dir.path(),
            &fixture.store,
            &fixture.binding,
            &[],
            notifier,
        )
        .unwrap(),
    );
    unlock(&session, &fixture);
    let draft = session.client.recipientless_compose_draft().unwrap();
    let before = session.client.compose_drafts().unwrap().len();

    let saved = save_draft_for_window(
        &state(&fixture),
        crate::tray::MAIN,
        session.clone(),
        input(
            &draft.draft_id.to_string(),
            &draft.conversation_id.to_string(),
            "autosaved",
            &[],
            &draft.revision.to_string(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(notifications.load(Ordering::Relaxed), 0);
    assert_eq!(session.client.compose_drafts().unwrap().len(), before);
    assert_eq!(saved.id, draft.draft_id.to_string());
    assert_eq!(saved.conversation_id, draft.conversation_id.to_string());
}

#[tokio::test]
async fn normal_autosave_targets_main_and_matching_composers_without_broad_notify() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let notifications = Arc::new(AtomicUsize::new(0));
    let notifier = {
        let notifications = notifications.clone();
        Arc::new(move || {
            notifications.fetch_add(1, Ordering::Relaxed);
        })
    };
    let session = Arc::new(
        crate::session::open_session(
            fixture.dir.path(),
            &fixture.store,
            &fixture.binding,
            &[],
            notifier,
        )
        .unwrap(),
    );
    unlock(&session, &fixture);
    let draft = session.client.recipientless_compose_draft().unwrap();
    let conversation = draft.conversation_id.to_string();
    let state = state(&fixture);

    let saved = save_draft_for_window(
        &state,
        crate::tray::MAIN,
        session.clone(),
        input(
            &draft.draft_id.to_string(),
            &conversation,
            "autosaved",
            &[],
            &draft.revision.to_string(),
        ),
    )
    .await;

    let targets = draft_event_target_labels_after_save(
        &state,
        &session,
        &saved,
        false,
        true,
        [
            crate::tray::MAIN,
            &label(&conversation),
            &label(&uuid::Uuid::new_v4().to_string()),
        ],
    );
    assert_eq!(
        targets,
        vec![crate::tray::MAIN.to_owned(), label(&conversation)]
    );
    assert_eq!(notifications.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn draft_event_targets_composer_after_move_and_not_unrelated_composer() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let target = incoming(&session, "+15555550100", "history");
    let source = session.client.recipientless_compose_draft().unwrap();
    let source_id = source.conversation_id.to_string();
    let window = label(&source_id);
    let state = state(&fixture);

    let saved = save_draft_for_window(
        &state,
        &window,
        session.clone(),
        input(
            &source.draft_id.to_string(),
            &source_id,
            "draft",
            &["+15555550100"],
            "0",
        ),
    )
    .await;

    let moved = saved.as_ref().unwrap();
    assert_eq!(moved.conversation_id, target);
    let destination = label(&target);
    let targets = draft_event_target_labels_after_save(
        &state,
        &session,
        &saved,
        false,
        true,
        [
            crate::tray::MAIN,
            window.as_str(),
            destination.as_str(),
            &label(&uuid::Uuid::new_v4().to_string()),
        ],
    );
    assert_eq!(
        targets,
        vec![crate::tray::MAIN.to_owned(), window.clone(), destination]
    );

    let original = crate::DraftView {
        id: moved.id.clone(),
        conversation_id: source_id,
        text: moved.text.clone(),
        recipient_ids: moved.recipient_ids.clone(),
        attachment_ids: moved.attachment_ids.clone(),
        attachments: moved.attachments.clone(),
        gateway_id: moved.gateway_id.clone(),
        sim_id: moved.sim_id.clone(),
        revision: moved.revision.clone(),
        group_name: moved.group_name.clone(),
        sync: None,
    };
    assert_eq!(
        draft_event_target_labels_after_save(
            &state,
            &session,
            &Ok(original),
            false,
            true,
            [crate::tray::MAIN, window.as_str()],
        ),
        vec![crate::tray::MAIN]
    );
}

#[tokio::test]
async fn saved_draft_event_gate_blocks_failures_locked_and_replaced_sessions() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let draft = session.client.recipientless_compose_draft().unwrap();
    let state = state(&fixture);
    let saved = save_draft_for_window(
        &state,
        crate::tray::MAIN,
        session.clone(),
        input(
            &draft.draft_id.to_string(),
            &draft.conversation_id.to_string(),
            "saved",
            &[],
            &draft.revision.to_string(),
        ),
    )
    .await;
    assert_eq!(
        draft_event_target_labels_after_save(
            &state,
            &session,
            &saved,
            false,
            true,
            [crate::tray::MAIN],
        ),
        vec![crate::tray::MAIN]
    );
    for (locked, current) in [(true, true), (false, false)] {
        assert!(draft_event_target_labels_after_save(
            &state,
            &session,
            &saved,
            locked,
            current,
            [
                crate::tray::MAIN,
                label(&draft.conversation_id.to_string()).as_str(),
            ],
        )
        .is_empty());
    }
    let failed = save_draft_for_window(
        &state,
        crate::tray::MAIN,
        session.clone(),
        input(
            &draft.draft_id.to_string(),
            &draft.conversation_id.to_string(),
            "stale",
            &[],
            "999",
        ),
    )
    .await;

    assert!(failed.is_err());
    assert!(draft_event_target_labels_after_save(
        &state,
        &session,
        &failed,
        false,
        true,
        [
            crate::tray::MAIN,
            label(&draft.conversation_id.to_string()).as_str(),
        ],
    )
    .is_empty());
}

/// Saves a recipient-bearing draft that moves into an existing conversation.
fn saved_draft_for_target(
    session: &crate::session::Session,
    text: &str,
) -> (String, crate::DraftView) {
    let target = incoming(session, "+15555550100", "history");
    let source = session.client.recipientless_compose_draft().unwrap();
    let saved = session
        .save_draft(&input(
            &source.draft_id.to_string(),
            &source.conversation_id.to_string(),
            text,
            &["+15555550100"],
            "0",
        ))
        .unwrap();
    assert_eq!(saved.conversation_id, target);
    (target, saved)
}

pub(super) fn synced_pending_draft(
    session: &crate::session::Session,
) -> (String, crate::DraftView, crate::DraftView) {
    session.client.set_draft_sync_supported(true).unwrap();
    let (target, accepted) = saved_draft_for_target(session, "accepted");
    let push = session.client.pending_draft_pushes().unwrap().remove(0);
    session
        .client
        .record_draft_push(
            push.draft_id,
            push.revision_id,
            DraftPushOutcome::Accepted {
                branch_id: uuid::Uuid::from_u128(1),
                expires_at_ms: 4_102_444_800_000,
                conflict: false,
            },
        )
        .unwrap();
    let pending = session
        .save_draft(&input(
            &accepted.id,
            &target,
            "pending",
            &["+15555550100"],
            &accepted.revision,
        ))
        .unwrap();
    assert_eq!(session.client.pending_draft_pushes().unwrap().len(), 1);
    (target, accepted, pending)
}

pub(super) fn known_gateway(session: &crate::session::Session) -> String {
    let gateway_id = uuid::Uuid::new_v4().to_string();
    session.set_status(|status| {
        status.gateways = vec![gateway(&gateway_id, true, true)];
        status.gateways_known = true;
    });
    gateway_id
}

pub(super) fn pending_send_input(
    target: &str,
    draft: &crate::DraftView,
    gateway_id: &str,
) -> crate::DraftInput {
    routed(
        input(&draft.id, target, "", &[], &draft.revision),
        gateway_id,
        "sim-1",
    )
}

fn put_response(conflict: bool, duplicate: bool, revision_id: &str) -> String {
    json!({
        "branch_id": uuid::Uuid::from_u128(1),
        "revision_id": revision_id,
        "expires_at": "2099-12-01T00:00:00Z",
        "conflict": conflict,
        "duplicate": duplicate,
    })
    .to_string()
}

#[tokio::test]
async fn pending_synced_draft_send_pushes_then_remotely_accepts_once() {
    let (origin, seen) = crate::contacts::tests::mock_server(|method, path, body| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (
                200,
                put_response(false, false, path.rsplit('/').next().unwrap()),
            );
        }
        if method == "POST" && path.ends_with("/send") {
            let command_id = serde_json::from_str::<serde_json::Value>(body).unwrap()["command_id"]
                .as_str()
                .unwrap()
                .to_owned();
            return (
                200,
                json!({ "command_id": command_id, "duplicate": false }).to_string(),
            );
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);

    let sent = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session,
        pending_send_input(&target, &pending, &gateway_id),
    )
    .await
    .unwrap();

    assert!(sent.accepted);
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.iter()
            .filter(|request| request.method == "PUT")
            .count(),
        1
    );
    assert_eq!(
        seen.iter()
            .filter(|request| request.path.ends_with("/send"))
            .count(),
        1
    );
}

#[tokio::test]
async fn bare_unauthorized_send_is_not_proof_of_refusal() {
    for body in ["{}", "not-json"] {
        let (origin, _) = crate::contacts::tests::mock_server(move |method, path, _| {
            if method == "PUT" && path.starts_with("/v1/drafts/") {
                return (
                    200,
                    put_response(false, false, path.rsplit('/').next().unwrap()),
                );
            }
            if method == "POST" && path.ends_with("/send") {
                return (401, body.into());
            }
            (404, "{}".into())
        })
        .await;
        let fixture = fixture_at(&origin);
        let session = Arc::new(open(&fixture, &fixture.binding, &[]));
        unlock(&session, &fixture);
        let gateway = known_gateway(&session);
        let (target, _, pending) = synced_pending_draft(&session);
        let error = send_draft_for_window(
            &state(&fixture),
            &label(&target),
            session.clone(),
            pending_send_input(&target, &pending, &gateway),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "draft-send-unconfirmed");
    }
}

#[tokio::test]
async fn coded_unauthorized_refuses_only_fresh_send() {
    for code in ["invalid_bearer", "missing_bearer"] {
        for reused in [false, true] {
            let attempts = Arc::new(AtomicUsize::new(0));
            let server_attempts = attempts.clone();
            let (origin, seen) = crate::contacts::tests::mock_server(move |method, path, _| {
                if method == "PUT" && path.starts_with("/v1/drafts/") {
                    return (
                        200,
                        put_response(false, false, path.rsplit('/').next().unwrap()),
                    );
                }
                if method == "POST" && path.ends_with("/send") {
                    if reused && server_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                        return (500, "{}".into());
                    }
                    return (401, json!({"code": code}).to_string());
                }
                (404, "{}".into())
            })
            .await;
            let fixture = fixture_at(&origin);
            let session = Arc::new(open(&fixture, &fixture.binding, &[]));
            unlock(&session, &fixture);
            let gateway = known_gateway(&session);
            let (target, _, pending) = synced_pending_draft(&session);
            if reused {
                let error = send_draft_for_window(
                    &state(&fixture),
                    &label(&target),
                    session.clone(),
                    pending_send_input(&target, &pending, &gateway),
                )
                .await
                .unwrap_err();
                assert_eq!(error.code, "draft-send-unconfirmed");
            }
            let mut input = pending_send_input(&target, &pending, &gateway);
            input.expected_revision = session
                .client
                .compose_draft(pending.id.parse().unwrap())
                .unwrap()
                .unwrap()
                .revision
                .to_string();
            let error = send_draft_for_window(
                &state(&fixture),
                &label(&target),
                session.clone(),
                crate::copy_draft_input(&input),
            )
            .await
            .unwrap_err();
            assert_eq!(
                error.code,
                if reused {
                    "draft-send-unconfirmed"
                } else {
                    "revoked"
                }
            );
            input.expected_revision = session
                .client
                .compose_draft(pending.id.parse().unwrap())
                .unwrap()
                .unwrap()
                .revision
                .to_string();
            let gate = crate::gate_draft_send(&session, &input).unwrap().unwrap();
            assert_eq!(gate.reused_intent, reused);
            if reused {
                let seen = seen.lock().unwrap();
                let commands: Vec<_> = seen
                    .iter()
                    .filter(|r| r.path.ends_with("/send"))
                    .map(|r| {
                        serde_json::from_str::<serde_json::Value>(&r.body).unwrap()["command_id"]
                            .clone()
                    })
                    .collect();
                assert_eq!(commands.len(), 2);
                assert_eq!(commands[0], commands[1]);
            }
        }
    }
}

#[tokio::test]
async fn fresh_policy_denial_refuses_but_retry_denial_remains_uncertain() {
    for ambiguous_first in [false, true] {
        let count = Arc::new(AtomicUsize::new(0));
        let posts = count.clone();
        let (origin, seen) = crate::contacts::tests::mock_server(move |method, path, _| {
            if method == "PUT" && path.starts_with("/v1/drafts/") {
                return (
                    200,
                    put_response(false, false, path.rsplit('/').next().unwrap()),
                );
            }
            if method == "POST" && path.ends_with("/send") {
                let attempt = posts.fetch_add(1, Ordering::SeqCst);
                if ambiguous_first && attempt == 0 {
                    return (500, "{}".into());
                }
                return (403, r#"{"code":"operation_not_permitted"}"#.into());
            }
            (404, "{}".into())
        })
        .await;
        let fixture = fixture_at(&origin);
        let session = Arc::new(open(&fixture, &fixture.binding, &[]));
        unlock(&session, &fixture);
        let gateway = known_gateway(&session);
        let (target, _, pending) = synced_pending_draft(&session);
        if ambiguous_first {
            let error = send_draft_for_window(
                &state(&fixture),
                &label(&target),
                session.clone(),
                pending_send_input(&target, &pending, &gateway),
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, "draft-send-unconfirmed");
        }
        let mut retry_input = pending_send_input(&target, &pending, &gateway);
        retry_input.expected_revision = session
            .client
            .compose_draft(pending.id.parse().unwrap())
            .unwrap()
            .unwrap()
            .revision
            .to_string();
        let error = send_draft_for_window(
            &state(&fixture),
            &label(&target),
            session.clone(),
            retry_input,
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.code,
            if ambiguous_first {
                "draft-send-unconfirmed"
            } else {
                "server-rejected"
            }
        );
        let mut gate_input = pending_send_input(&target, &pending, &gateway);
        gate_input.expected_revision = session
            .client
            .compose_draft(pending.id.parse().unwrap())
            .unwrap()
            .unwrap()
            .revision
            .to_string();
        let gate = crate::gate_draft_send(&session, &gate_input)
            .unwrap()
            .unwrap();
        assert_eq!(gate.reused_intent, ambiguous_first);
        if ambiguous_first {
            let seen = seen.lock().unwrap();
            let commands: Vec<_> = seen
                .iter()
                .filter(|r| r.path.ends_with("/send"))
                .map(|r| {
                    serde_json::from_str::<serde_json::Value>(&r.body).unwrap()["command_id"]
                        .clone()
                })
                .collect();
            assert_eq!(commands.len(), 2);
            assert_eq!(commands[0], commands[1]);
        }
    }
}

#[tokio::test]
async fn ambiguous_post_requires_explicit_retry_with_same_command() {
    let (origin, seen) = crate::contacts::tests::mock_server(|method, path, _| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (
                200,
                put_response(false, false, path.rsplit('/').next().unwrap()),
            );
        }
        if method == "POST" && path.ends_with("/send") {
            return (500, "{}".into());
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    for _ in 0..2 {
        let mut input = pending_send_input(&target, &pending, &gateway_id);
        input.expected_revision = session
            .client
            .compose_draft(pending.id.parse().unwrap())
            .unwrap()
            .unwrap()
            .revision
            .to_string();
        let error =
            send_draft_for_window(&state(&fixture), &label(&target), session.clone(), input)
                .await
                .unwrap_err();
        assert_eq!(error.code, "draft-send-unconfirmed");
        let prepared_revision = session
            .client
            .compose_draft(pending.id.parse().unwrap())
            .unwrap()
            .unwrap()
            .revision;
        assert!(prepared_revision > pending.revision.parse::<u64>().unwrap());
        assert_eq!(
            serde_json::to_value(&error).unwrap()["submittedRevision"],
            prepared_revision.to_string()
        );
    }
    let seen = seen.lock().unwrap();
    let posts: Vec<_> = seen
        .iter()
        .filter(|request| request.path.ends_with("/send"))
        .collect();
    assert_eq!(posts.len(), 2);
    let first: serde_json::Value = serde_json::from_str(&posts[0].body).unwrap();
    let second: serde_json::Value = serde_json::from_str(&posts[1].body).unwrap();
    assert_eq!(first["command_id"], second["command_id"]);
}

#[tokio::test]
async fn edited_send_replaces_ambiguous_intent_only_after_fresh_head_ack() {
    let posts = Arc::new(AtomicUsize::new(0));
    let count = posts.clone();
    let (origin, seen) = crate::contacts::tests::mock_server(move |method, path, body| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (
                200,
                put_response(false, false, path.rsplit('/').next().unwrap()),
            );
        }
        if method == "POST" && path.ends_with("/send") {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                return (500, "{}".into());
            }
            let command_id =
                serde_json::from_str::<serde_json::Value>(body).unwrap()["command_id"].clone();
            return (
                200,
                json!({ "command_id": command_id, "duplicate": false }).to_string(),
            );
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    let first = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session.clone(),
        pending_send_input(&target, &pending, &gateway_id),
    )
    .await
    .unwrap_err();
    assert_eq!(first.code, "draft-send-unconfirmed");
    let current_revision = session
        .client
        .compose_draft(pending.id.parse().unwrap())
        .unwrap()
        .unwrap()
        .revision
        .to_string();
    let edited = session
        .save_draft(&input(
            &pending.id,
            &target,
            "edited",
            &["+15555550100"],
            &current_revision,
        ))
        .unwrap();
    let sent = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session.clone(),
        pending_send_input(&target, &edited, &gateway_id),
    )
    .await
    .unwrap();
    assert!(sent.accepted);
    let messages = session.client.messages(target.parse().unwrap()).unwrap();
    assert!(messages
        .iter()
        .any(|message| message.payload.body == "edited"));
    assert!(!messages
        .iter()
        .any(|message| message.payload.body == "pending"));
    let seen = seen.lock().unwrap();
    let posts: Vec<_> = seen
        .iter()
        .filter(|request| request.path.ends_with("/send"))
        .collect();
    assert_eq!(posts.len(), 2);
    let first: serde_json::Value = serde_json::from_str(&posts[0].body).unwrap();
    let second: serde_json::Value = serde_json::from_str(&posts[1].body).unwrap();
    assert_ne!(first["command_id"], second["command_id"]);
    let puts: Vec<_> = seen
        .iter()
        .filter(|request| request.method == "PUT")
        .collect();
    assert_eq!(puts.len(), 2);
    let second_put: serde_json::Value = serde_json::from_str(&puts[1].body).unwrap();
    assert_eq!(second_put["base_revision_id"], first["revision_id"]);
}

#[tokio::test]
async fn newer_draft_blocked_by_older_terminal_is_not_the_current_send() {
    let puts = Arc::new(AtomicUsize::new(0));
    let count = puts.clone();
    let (origin, seen) = crate::contacts::tests::mock_server(move |method, path, _| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            if count.fetch_add(1, Ordering::SeqCst) > 0 {
                return (410, json!({"code":"draft_sent"}).to_string());
            }
            return (
                200,
                put_response(false, false, path.rsplit('/').next().unwrap()),
            );
        }
        if method == "POST" && path.ends_with("/send") {
            return (500, "{}".into());
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    let first = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session.clone(),
        pending_send_input(&target, &pending, &gateway),
    )
    .await
    .unwrap_err();
    assert_eq!(first.code, "draft-send-unconfirmed");
    let current = session
        .client
        .compose_draft(pending.id.parse().unwrap())
        .unwrap()
        .unwrap();
    let edited = session
        .save_draft(&routed(
            input(
                &pending.id,
                &target,
                "newer",
                &["+15555550100"],
                &current.revision.to_string(),
            ),
            &gateway,
            "sim-1",
        ))
        .unwrap();
    let second = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session,
        pending_send_input(&target, &edited, &gateway),
    )
    .await
    .unwrap_err();
    assert_eq!(second.code, "draft-earlier-send-unconfirmed");
    assert!(serde_json::to_value(&second)
        .unwrap()
        .get("submittedRevision")
        .is_none());
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.path.ends_with("/send"))
            .count(),
        1
    );
}

#[tokio::test]
async fn duplicate_head_ack_does_not_release_an_ambiguous_old_intent() {
    let puts = Arc::new(AtomicUsize::new(0));
    let count = puts.clone();
    let (origin, seen) = crate::contacts::tests::mock_server(move |method, path, _| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            let duplicate = count.fetch_add(1, Ordering::SeqCst) > 0;
            return (
                200,
                put_response(false, duplicate, path.rsplit('/').next().unwrap()),
            );
        }
        if method == "POST" && path.ends_with("/send") {
            return (500, "{}".into());
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    let outbox_before = session.client.pending_outbox_count().unwrap();
    let first = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session.clone(),
        pending_send_input(&target, &pending, &gateway_id),
    )
    .await
    .unwrap_err();
    assert_eq!(first.code, "draft-send-unconfirmed");
    let current_revision = session
        .client
        .compose_draft(pending.id.parse().unwrap())
        .unwrap()
        .unwrap()
        .revision
        .to_string();
    let edited = session
        .save_draft(&input(
            &pending.id,
            &target,
            "edited",
            &["+15555550100"],
            &current_revision,
        ))
        .unwrap();
    let second = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session.clone(),
        pending_send_input(&target, &edited, &gateway_id),
    )
    .await
    .unwrap_err();
    assert_eq!(second.code, "draft-earlier-send-unconfirmed");
    assert_eq!(
        session.client.pending_outbox_count().unwrap(),
        outbox_before
    );
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.path.ends_with("/send"))
            .count(),
        1
    );
}

#[tokio::test]
async fn edited_send_can_join_worker_ack_of_new_head() {
    let posts = Arc::new(AtomicUsize::new(0));
    let count = posts.clone();
    let (origin, seen) = crate::contacts::tests::mock_server(move |method, path, body| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (
                200,
                put_response(false, false, path.rsplit('/').next().unwrap()),
            );
        }
        if method == "POST" && path.ends_with("/send") {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                return (500, "{}".into());
            }
            let command_id =
                serde_json::from_str::<serde_json::Value>(body).unwrap()["command_id"].clone();
            return (
                200,
                json!({"command_id": command_id, "duplicate": false}).to_string(),
            );
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    let first = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session.clone(),
        pending_send_input(&target, &pending, &gateway),
    )
    .await
    .unwrap_err();
    assert_eq!(first.code, "draft-send-unconfirmed");
    let current = session
        .client
        .compose_draft(pending.id.parse().unwrap())
        .unwrap()
        .unwrap()
        .revision
        .to_string();
    let edited = session
        .save_draft(&routed(
            input(&pending.id, &target, "edited", &["+15555550100"], &current),
            &gateway,
            "sim-1",
        ))
        .unwrap();
    let id = pending.id.parse().unwrap();
    let lock = session.draft_push_lock(id);
    let guard = lock.lock().await;
    let result = crate::sync::push_draft_now(&session, id, edited.revision.parse().unwrap(), 0)
        .await
        .unwrap();
    assert!(matches!(
        result,
        crate::sync::DraftPushNow::Accepted {
            conflict: false,
            ..
        }
    ));
    drop(guard);
    drop(lock);
    drop(session);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    session.set_status(|status| {
        status.gateways = vec![crate::tests::gateway(&gateway, true, true)];
        status.gateways_known = true;
    });
    let sent = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session,
        pending_send_input(&target, &edited, &gateway),
    )
    .await
    .unwrap();
    assert!(sent.accepted);
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "PUT")
            .count(),
        2
    );
}

#[tokio::test]
async fn conflicting_inline_push_requires_review_without_remote_send() {
    for duplicate in [false, true] {
        let (origin, seen) = crate::contacts::tests::mock_server(move |method, path, _| {
            if method == "PUT" && path.starts_with("/v1/drafts/") {
                return (
                    200,
                    put_response(true, duplicate, path.rsplit('/').next().unwrap()),
                );
            }
            (404, "{}".into())
        })
        .await;
        let fixture = fixture_at(&origin);
        let session = Arc::new(open(&fixture, &fixture.binding, &[]));
        unlock(&session, &fixture);
        let gateway_id = known_gateway(&session);
        let (target, _, pending) = synced_pending_draft(&session);

        let error = send_draft_for_window(
            &state(&fixture),
            &label(&target),
            session,
            pending_send_input(&target, &pending, &gateway_id),
        )
        .await
        .unwrap_err();

        assert_eq!(error.code, "draft-review-required");
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|request| request.path.ends_with("/send"))
                .count(),
            0
        );
    }
}

#[tokio::test]
async fn conflicting_ack_remains_review_required_after_reopen() {
    let (origin, seen) = crate::contacts::tests::mock_server(|method, path, _| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (
                200,
                put_response(true, false, path.rsplit('/').next().unwrap()),
            );
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    let first = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session.clone(),
        pending_send_input(&target, &pending, &gateway),
    )
    .await
    .unwrap_err();
    assert_eq!(first.code, "draft-review-required");
    let revision = session
        .client
        .compose_draft(pending.id.parse().unwrap())
        .unwrap()
        .unwrap()
        .revision
        .to_string();
    drop(session);
    let reopened = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&reopened, &fixture);
    let gateway = known_gateway(&reopened);
    let mut input = pending_send_input(&target, &pending, &gateway);
    input.expected_revision = revision;
    let capture = crate::diagnostics::start_capture();
    let second = send_draft_for_window(&state(&fixture), &label(&target), reopened, input)
        .await
        .unwrap_err();
    let records = crate::diagnostics::finish_capture(capture);
    let review_count = records
        .iter()
        .filter(|(event, fields)| {
            *event == 37
                && fields.contains(&(74, crate::diagnostics::drafts::Stage::Preflight as i64))
                && fields.contains(&(29, crate::diagnostics::drafts::Reason::Review as i64))
        })
        .count();
    assert_eq!(review_count, 1);
    assert_eq!(second.code, "draft-review-required");
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.path.ends_with("/send"))
            .count(),
        0
    );
}

#[tokio::test]
async fn pre_post_refusal_aborts_only_fresh_intent() {
    let (origin, _) = crate::contacts::tests::mock_server(|method, path, _| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (
                200,
                put_response(false, false, path.rsplit('/').next().unwrap()),
            );
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    let input = pending_send_input(&target, &pending, &gateway);
    let (gateways, known) = session.gateways();
    let prepared = peppy_desktop_api::compose::prepare_draft_send(
        &session.client,
        &input,
        known.then_some(gateways.as_slice()),
    )
    .map_err(crate::session::compose_error)
    .unwrap();
    let revision = prepared.expected_revision.parse().unwrap();
    let id = prepared.id.parse().unwrap();
    let lock = session.draft_push_lock(id);
    let _guard = lock.lock().await;
    crate::sync::push_draft_now(&session, id, prepared.expected_revision.parse().unwrap(), 0)
        .await
        .unwrap();
    let fresh = crate::gate_draft_send(&session, &prepared)
        .unwrap()
        .unwrap();
    assert!(!fresh.reused_intent);
    let first_command = fresh.remote.as_ref().unwrap().command_id;
    let error = crate::refuse_pre_post(
        &session,
        &fresh,
        revision,
        BridgeError::new("stale-draft", "stale"),
    )
    .await
    .unwrap();
    assert_eq!(error.code, "stale-draft");
    let replacement = crate::gate_draft_send(&session, &prepared)
        .unwrap()
        .unwrap();
    assert!(!replacement.reused_intent);
    assert_ne!(
        replacement.remote.as_ref().unwrap().command_id,
        first_command
    );
    let reused = crate::gate_draft_send(&session, &prepared)
        .unwrap()
        .unwrap();
    assert!(reused.reused_intent);
    let command = reused.remote.as_ref().unwrap().command_id;
    let error = crate::refuse_pre_post(
        &session,
        &reused,
        revision,
        BridgeError::new("stale-draft", "stale"),
    )
    .await
    .unwrap();
    assert_eq!(error.code, "draft-send-unconfirmed");
    let still_pending = crate::gate_draft_send(&session, &prepared)
        .unwrap()
        .unwrap();
    assert_eq!(still_pending.remote.unwrap().command_id, command);
}

#[tokio::test]
async fn offline_inline_push_returns_sync_offline_without_remote_send() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);

    let error = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session,
        pending_send_input(&target, &pending, &gateway_id),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code, "draft-sync-offline");
}

#[tokio::test]
async fn transient_inline_put_returns_server_unavailable_without_post() {
    let (origin, seen) = crate::contacts::tests::mock_server(|method, path, _| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (503, "{}".into());
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    let error = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session,
        pending_send_input(&target, &pending, &gateway),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "server-unavailable");
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.path.ends_with("/send"))
            .count(),
        0
    );
}

#[tokio::test]
async fn terminal_inline_push_returns_draft_sent_without_remote_send() {
    let (origin, seen) = crate::contacts::tests::mock_server(|method, path, _| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (410, json!({ "code": "draft_sent" }).to_string());
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);

    let error = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session,
        pending_send_input(&target, &pending, &gateway_id),
    )
    .await
    .unwrap_err();

    assert_eq!(error.code, "draft-sent");
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.path.ends_with("/send"))
            .count(),
        0
    );
}

#[tokio::test]
async fn unrelated_draft_work_does_not_block_send() {
    let (origin, seen) = crate::contacts::tests::mock_server(|method, path, body| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (
                200,
                put_response(false, false, path.rsplit('/').next().unwrap()),
            );
        }
        if method == "POST" && path.ends_with("/send") {
            let command_id = serde_json::from_str::<serde_json::Value>(body).unwrap()["command_id"]
                .as_str()
                .unwrap()
                .to_owned();
            return (
                200,
                json!({ "command_id": command_id, "duplicate": false }).to_string(),
            );
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    let unrelated = session.draft_push_lock(peppy_client_core::DraftId(uuid::Uuid::new_v4()));
    let lock = unrelated.lock().await;

    let sent = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session.clone(),
        pending_send_input(&target, &pending, &gateway_id),
    )
    .await
    .expect("unrelated work must not block this draft");
    drop(lock);
    assert!(sent.accepted);
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.path.ends_with("/send"))
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unrelated_inflight_put_does_not_block_target_send() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let unrelated = uuid::Uuid::new_v4();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let seen = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let (server_started, server_release, server_seen) =
        (started.clone(), release.clone(), seen.clone());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (started, release, seen) = (
                server_started.clone(),
                server_release.clone(),
                server_seen.clone(),
            );
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut buffer = [0; 8192];
                let end = loop {
                    let n = socket.read(&mut buffer).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    data.extend_from_slice(&buffer[..n]);
                    if let Some(index) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        break index + 4;
                    }
                };
                let head = String::from_utf8_lossy(&data[..end]).to_string();
                let length = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                while data.len() < end + length {
                    let n = socket.read(&mut buffer).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    data.extend_from_slice(&buffer[..n]);
                }
                let mut words = head.split_whitespace();
                let method = words.next().unwrap_or("").to_owned();
                let path = words.next().unwrap_or("").to_owned();
                let body = String::from_utf8_lossy(&data[end..]).to_string();
                seen.lock().unwrap().push((method.clone(), path.clone()));
                let reply = if method == "PUT" {
                    if path.contains(&unrelated.to_string()) {
                        started.notify_one();
                        release.notified().await;
                    }
                    put_response(false, false, path.rsplit('/').next().unwrap())
                } else if method == "POST" && path.ends_with("/send") {
                    let command_id = serde_json::from_str::<serde_json::Value>(&body).unwrap()
                        ["command_id"]
                        .clone();
                    json!({"command_id": command_id, "duplicate": false}).to_string()
                } else {
                    "{}".to_string()
                };
                let response = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", reply.len(), reply);
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    let worker_session = session.clone();
    let worker = tokio::spawn(async move {
        let lock = worker_session.draft_push_lock(peppy_client_core::DraftId(unrelated));
        let _guard = lock.lock().await;
        let revision = uuid::Uuid::new_v4();
        worker_session
            .api
            .put_json::<_, serde_json::Value>(
                &format!("/v1/drafts/{unrelated}/revisions/{revision}"),
                &json!({}),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    let sent = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session,
        pending_send_input(&target, &pending, &gateway),
    )
    .await
    .unwrap();
    assert!(sent.accepted);
    assert!(!worker.is_finished());
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|(method, path)| method == "POST" && path.ends_with("/send"))
            .count(),
        1
    );
    release.notify_one();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn held_draft_push_lock_times_out_then_allows_a_later_send() {
    let (origin, seen) = crate::contacts::tests::mock_server(|method, path, body| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (
                200,
                put_response(false, false, path.rsplit('/').next().unwrap()),
            );
        }
        if method == "POST" && path.ends_with("/send") {
            let command_id = serde_json::from_str::<serde_json::Value>(body).unwrap()["command_id"]
                .as_str()
                .unwrap()
                .to_owned();
            return (
                200,
                json!({ "command_id": command_id, "duplicate": false }).to_string(),
            );
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    let draft_lock = session.draft_push_lock(pending.id.parse().unwrap());
    let lock = draft_lock.lock().await;

    let error = send_draft_for_window(
        &state(&fixture),
        &label(&target),
        session.clone(),
        pending_send_input(&target, &pending, &gateway_id),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "draft-syncing");
    assert_eq!(error.message, "This draft is still syncing. Try again.");
    drop(lock);

    let mut current = pending_send_input(&target, &pending, &gateway_id);
    current.expected_revision = session
        .client
        .compose_draft(pending.id.parse().unwrap())
        .unwrap()
        .unwrap()
        .revision
        .to_string();

    let sent = send_draft_for_window(&state(&fixture), &label(&target), session, current)
        .await
        .unwrap();
    assert!(sent.accepted);
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.path.ends_with("/send"))
            .count(),
        1
    );
}

#[tokio::test]
async fn released_draft_push_lock_before_timeout_allows_send() {
    let (origin, seen) = crate::contacts::tests::mock_server(|method, path, body| {
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (
                200,
                put_response(false, false, path.rsplit('/').next().unwrap()),
            );
        }
        if method == "POST" && path.ends_with("/send") {
            let command_id = serde_json::from_str::<serde_json::Value>(body).unwrap()["command_id"]
                .as_str()
                .unwrap()
                .to_owned();
            return (
                200,
                json!({ "command_id": command_id, "duplicate": false }).to_string(),
            );
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = known_gateway(&session);
    let (target, _, pending) = synced_pending_draft(&session);
    let draft_lock = session.draft_push_lock(pending.id.parse().unwrap());
    let lock = draft_lock.lock().await;
    let send_state = state(&fixture);
    let send_label = label(&target);
    let send_session = session.clone();
    let input = pending_send_input(&target, &pending, &gateway_id);
    let send = tokio::spawn(async move {
        send_draft_for_window(&send_state, &send_label, send_session, input).await
    });
    sleep(Duration::from_millis(50)).await;
    let puts = || {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "PUT")
            .count()
    };
    assert_eq!(puts(), 0, "the inline push must wait for the held lock");
    assert!(!send.is_finished());
    drop(lock);

    let sent = send.await.unwrap().unwrap();
    assert!(sent.accepted);
    assert_eq!(puts(), 1);
}

#[test]
fn resolved_draft_view_includes_its_attachment_dtos() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let notifications = Arc::new(AtomicUsize::new(0));
    let session =
        crate::session::open_session(fixture.dir.path(), &fixture.store, &fixture.binding, &[], {
            let notifications = notifications.clone();
            Arc::new(move || {
                notifications.fetch_add(1, Ordering::Relaxed);
            })
        })
        .unwrap();
    unlock(&session, &fixture);
    let source = fixture.dir.path().join("conflict-image.png");
    std::fs::write(&source, crate::media::tests::sample_png(2, 2)).unwrap();
    let attachment = session.prepare_attachment(&source).unwrap();
    let draft = session.client.recipientless_compose_draft().unwrap();
    let mut draft_input = input(
        &draft.draft_id.to_string(),
        &draft.conversation_id.to_string(),
        "image",
        &[],
        &draft.revision.to_string(),
    );
    draft_input.attachment_ids = vec![attachment.id.clone()];
    session.save_draft(&draft_input).unwrap();

    let resolved = resolve_draft_conflict_view(&session, draft.draft_id, None).unwrap();

    assert_eq!(resolved.attachment_ids, vec![attachment.id.clone()]);
    assert_eq!(resolved.attachments.unwrap()[0].id, attachment.id);
    assert_eq!(notifications.load(Ordering::Relaxed), 1);
}

#[test]
fn resolved_draft_view_unions_local_and_conflict_attachment_dtos() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open(&fixture, &fixture.binding, &[]);
    unlock(&session, &fixture);
    let local_path = fixture.dir.path().join("local-image.png");
    let conflict_path = fixture.dir.path().join("conflict-image.png");
    std::fs::write(&local_path, crate::media::tests::sample_png(2, 2)).unwrap();
    std::fs::write(&conflict_path, crate::media::tests::sample_png(3, 3)).unwrap();
    let local = session.prepare_attachment(&local_path).unwrap();
    let conflict = session.prepare_attachment(&conflict_path).unwrap();
    let draft = session.client.recipientless_compose_draft().unwrap();
    let mut draft_input = input(
        &draft.draft_id.to_string(),
        &draft.conversation_id.to_string(),
        "image",
        &[],
        &draft.revision.to_string(),
    );
    draft_input.attachment_ids = vec![local.id.clone()];
    session.save_draft(&draft_input).unwrap();
    let current = session
        .client
        .compose_draft(draft.draft_id)
        .unwrap()
        .unwrap();

    let view = draft_view_with_conflict_attachments(
        &session,
        &current,
        vec![conflict.id.parse().unwrap()],
    )
    .unwrap();

    let attachments = view.attachments.unwrap();
    assert_eq!(attachments.len(), 2);
    assert!(attachments
        .iter()
        .any(|attachment| attachment.id == local.id));
    assert!(attachments
        .iter()
        .any(|attachment| attachment.id == conflict.id));
}

#[tokio::test]
async fn accepted_send_loads_the_retained_cleared_draft_for_matching_composers_only() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = uuid::Uuid::new_v4().to_string();
    session.set_status(|status| {
        status.gateways = vec![gateway(&gateway_id, true, true)];
        status.gateways_known = true;
    });
    let (target, saved) = saved_draft_for_target(&session, "hello");
    let state = state(&fixture);
    let window = label(&target);

    let sent = send_draft_for_window(
        &state,
        &window,
        session.clone(),
        routed(
            input(&saved.id, &target, "", &[], &saved.revision),
            &gateway_id,
            "sim-1",
        ),
    )
    .await;
    let accepted = sent.as_ref().is_ok_and(|sent| sent.accepted);
    assert!(accepted);
    let sent_revision = sent.as_ref().unwrap().revision.clone();

    let cleared = cleared_draft_after_accepted_send(&session, &saved.id, accepted).unwrap();
    assert_eq!(cleared.id, saved.id);
    assert_eq!(cleared.conversation_id, target);
    assert_eq!(cleared.text, "");
    assert!(cleared.attachment_ids.is_empty());
    assert_eq!(cleared.recipient_ids, vec!["+15555550100".to_string()]);
    assert_eq!(cleared.gateway_id.as_deref(), Some(gateway_id.as_str()));
    assert_eq!(cleared.sim_id.as_deref(), Some("sim-1"));
    assert_eq!(Some(cleared.revision.clone()), sent_revision);

    let unrelated = label(&uuid::Uuid::new_v4().to_string());
    let locked = cleared_draft_after_accepted_send(&session, &saved.id, accepted).unwrap();
    assert!(draft_event_target_labels_after_save(
        &state,
        &session,
        &Ok(locked),
        true,
        true,
        [crate::tray::MAIN, window.as_str()],
    )
    .is_empty());
    assert_eq!(
        draft_event_target_labels_after_save(
            &state,
            &session,
            &Ok(cleared),
            false,
            true,
            [crate::tray::MAIN, window.as_str(), unrelated.as_str()],
        ),
        vec![crate::tray::MAIN.to_owned(), window]
    );
}

#[tokio::test]
async fn rejected_send_retains_the_draft_and_loads_no_cleared_broadcast() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = uuid::Uuid::new_v4().to_string();
    let (target, saved) = saved_draft_for_target(&session, "hello");
    let queued_before = session.client.pending_outbox_batch(10).unwrap().len();
    let state = state(&fixture);

    // Gateway capabilities are unknown, so the send is refused before anything is queued.
    let sent = send_draft_for_window(
        &state,
        &label(&target),
        session.clone(),
        routed(
            input(&saved.id, &target, "", &[], &saved.revision),
            &gateway_id,
            "sim-1",
        ),
    )
    .await;
    assert_eq!(sent.as_ref().unwrap_err().code, "gateways-unknown");
    let accepted = sent.as_ref().is_ok_and(|sent| sent.accepted);
    assert!(cleared_draft_after_accepted_send(&session, &saved.id, accepted).is_none());
    let draft = session
        .client
        .compose_draft(saved.id.parse().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(draft.text, "hello");
    assert_eq!(
        session.client.pending_outbox_batch(10).unwrap().len(),
        queued_before
    );
}

#[tokio::test]
async fn unnegotiated_attachment_send_is_denied_while_text_send_is_accepted() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let gateway_id = uuid::Uuid::new_v4().to_string();
    session.set_status(|status| {
        status.gateways = vec![gateway(&gateway_id, true, true)];
        status.gateways_known = true;
    });
    let (text_conversation, text_draft) = saved_draft_for_target(&session, "text");
    let state = state(&fixture);

    let sent = send_draft_for_window(
        &state,
        &label(&text_conversation),
        session.clone(),
        routed(
            input(
                &text_draft.id,
                &text_conversation,
                "",
                &[],
                &text_draft.revision,
            ),
            &gateway_id,
            "sim-1",
        ),
    )
    .await
    .unwrap();
    assert!(sent.accepted);

    let source = fixture.dir.path().join("unnegotiated-attachment.png");
    std::fs::write(&source, crate::media::tests::sample_png(8, 8)).unwrap();
    let attachment = session.prepare_attachment(&source).unwrap();
    let attachment_conversation = incoming(&session, "+15555550101", "history");
    let composer = session.client.recipientless_compose_draft().unwrap();
    let mut attachment_input = input(
        &composer.draft_id.to_string(),
        &composer.conversation_id.to_string(),
        "photo",
        &["+15555550101"],
        &composer.revision.to_string(),
    );
    attachment_input.attachment_ids = vec![attachment.id];
    let attachment_draft = session.save_draft(&attachment_input).unwrap();
    assert_eq!(attachment_draft.conversation_id, attachment_conversation);

    let error = send_draft_for_window(
        &state,
        &label(&attachment_conversation),
        session,
        routed(
            input(
                &attachment_draft.id,
                &attachment_conversation,
                "",
                &[],
                &attachment_draft.revision,
            ),
            &gateway_id,
            "sim-1",
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "attachment-retention-negotiating");
}

#[test]
fn contact_photo_set_payload_requires_negotiation_but_keep_remove_and_absent_do_not() {
    let update = |photo| {
        json!({
            "targetBookId": "book",
            "kind": "update",
            "contactId": "contact",
            "baseRevision": "1",
            "patches": [],
            "photo": photo,
        })
    };

    assert!(crate::contact_photo_requires_negotiation(&update(json!({
        "kind": "set",
        "croppedDataUrl": format!("data:image/png;base64,{}", STANDARD.encode(crate::media::tests::sample_png(8, 8)))
    })))
    .unwrap());
    assert!(!crate::contact_photo_requires_negotiation(&update(json!({"kind": "keep"}))).unwrap());
    assert!(
        !crate::contact_photo_requires_negotiation(&update(json!({"kind": "remove"}))).unwrap()
    );
    assert!(!crate::contact_photo_requires_negotiation(&json!({
        "targetBookId": "book",
        "kind": "update",
        "contactId": "contact",
        "baseRevision": "1",
        "patches": []
    }))
    .unwrap());
}

#[tokio::test]
async fn public_copy_storage_policy_removal_tombstones_the_local_attachment_not_the_remote_id() {
    async fn removed(
        AxumPath(remote): AxumPath<String>,
        AxumState(requested_remote): AxumState<Arc<std::sync::Mutex<Option<String>>>>,
    ) -> (StatusCode, Json<serde_json::Value>) {
        *requested_remote.lock().unwrap() = Some(remote);
        (
            StatusCode::GONE,
            Json(json!({"code": "attachment_removed_by_storage_policy"})),
        )
    }

    let requested_remote = Arc::new(std::sync::Mutex::new(None));
    let router = Router::new()
        .route("/v1/attachments/{remote}/public-copies", post(removed))
        .with_state(requested_remote.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let source = fixture.dir.path().join("local-only.png");
    std::fs::write(&source, crate::media::tests::sample_png(8, 8)).unwrap();
    let local = session.prepare_attachment(&source).unwrap();
    let local_id = local.id.parse().unwrap();
    let remote_id = uuid::Uuid::new_v4().to_string();
    assert_ne!(local.id, remote_id);

    let error = match upload_public_copy(
        &session,
        local_id,
        &remote_id,
        PreparedPublicCopy {
            bytes: vec![1],
            name: "copy.png".into(),
            width: 1,
            height: 1,
        },
    )
    .await
    {
        Ok(_) => panic!("a typed storage-policy removal must refuse public publication"),
        Err(error) => error,
    };

    assert_eq!(error.code, "attachment-removed");
    assert_eq!(
        requested_remote.lock().unwrap().as_deref(),
        Some(remote_id.as_str())
    );
    let state = session.client.attachment_retention_state(local_id).unwrap();
    assert_eq!(
        state.remote,
        peppy_client_core::RemoteAttachmentState::RemovedByStoragePolicy
    );
    assert!(state.local_available);
    server.abort();
}

#[tokio::test]
async fn accepted_send_without_a_readable_cleared_draft_broadcasts_nothing() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);

    assert!(cleared_draft_after_accepted_send(&session, "not-a-draft-id", true).is_none());
    assert!(
        cleared_draft_after_accepted_send(&session, &uuid::Uuid::new_v4().to_string(), true)
            .is_none()
    );
}

#[tokio::test]
async fn poisoned_composer_scope_limits_draft_event_to_main() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    unlock(&session, &fixture);
    let draft = session.client.recipientless_compose_draft().unwrap();
    let state = state(&fixture);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _scope = state.composer_scopes.lock().unwrap();
        panic!("poison composer scope");
    }));

    let saved = session
        .save_draft(&input(
            &draft.draft_id.to_string(),
            &draft.conversation_id.to_string(),
            "autosaved",
            &[],
            &draft.revision.to_string(),
        ))
        .unwrap();
    assert_eq!(
        draft_event_target_labels_after_save(
            &state,
            &session,
            &Ok(saved),
            false,
            true,
            [
                crate::tray::MAIN,
                label(&draft.conversation_id.to_string()).as_str(),
            ],
        ),
        vec![crate::tray::MAIN]
    );
}
