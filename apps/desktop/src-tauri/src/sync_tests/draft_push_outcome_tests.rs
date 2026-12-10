#[test]
fn review_sequences_are_canonical_signed_i64() {
    for invalid in ["", "-1", "01", "+1", "9223372036854775808"] {
        assert!(super::review_sequence(invalid).is_none(), "{invalid}");
    }
    assert_eq!(super::review_sequence("0"), Some(0));
    assert_eq!(
        super::review_sequence("9223372036854775807"),
        Some(i64::MAX)
    );
}

#[tokio::test]
async fn review_scan_requires_a_complete_valid_feed_before_clearing() {
    use crate::draft_command_tests::synced_pending_draft;
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let page = Arc::new(std::sync::Mutex::new(serde_json::json!({})));
    let served = page.clone();
    let (origin, _) = mock_server(move |_, _, _| (200, served.lock().unwrap().to_string())).await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    let (_, _, draft) = synced_pending_draft(&session);
    let push = session.client.pending_draft_pushes().unwrap().remove(0);
    let branch = uuid::Uuid::from_u128(1);
    session
        .client
        .record_draft_push(
            push.draft_id,
            push.revision_id,
            DraftPushOutcome::Accepted {
                branch_id: branch,
                expires_at_ms: 4_102_444_800_000,
                conflict: true,
            },
        )
        .unwrap();
    let id = draft.id.parse().unwrap();
    assert!(session.client.draft_conflict_review_pending(id).unwrap());
    let cursor = session.client.draft_sync_cursor().unwrap();
    let head = serde_json::json!({
        "kind": "head", "seq": "1", "draft_id": push.draft_id.0, "branch_id": branch,
        "revision_id": push.revision_id, "parent_revision_id": push.base_revision_id,
        "producer_device_id": uuid::Uuid::new_v4(), "sealed_record": URL_SAFE_NO_PAD.encode(&push.sealed_record),
        "attachment_ids": [], "expires_at": "2099-12-01T00:00:00Z",
        "accepted_at": "2026-01-01T00:00:00Z"
    });
    *page.lock().unwrap() =
        serde_json::json!({"changes":[head.clone()],"next_after":"2","more":false});
    reconcile_draft_reviews(&session).await.unwrap();
    assert!(session.client.draft_conflict_review_pending(id).unwrap());
    *page.lock().unwrap() = serde_json::json!({
        "changes": [
            {"kind":"terminal","seq":"1","draft_id":push.draft_id.0,"reason":"sent","command_id":null,"terminated_at":"2026-01-01T00:00:00Z"},
            {"kind":"branch_closed","seq":"2","draft_id":push.draft_id.0,"branch_id":branch,"reason":"superseded"}
        ], "next_after":"2","more":false
    });
    reconcile_draft_reviews(&session).await.unwrap();
    assert!(session.client.draft_conflict_review_pending(id).unwrap());
    *page.lock().unwrap() =
        serde_json::json!({"changes":[head.clone()],"next_after":"1","more":true});
    reconcile_draft_reviews(&session).await.unwrap();
    assert!(session.client.draft_conflict_review_pending(id).unwrap());
    *page.lock().unwrap() = serde_json::json!({"changes":[head],"next_after":"1","more":false});
    reconcile_draft_reviews(&session).await.unwrap();
    assert!(!session.client.draft_conflict_review_pending(id).unwrap());
    assert_eq!(session.client.draft_sync_cursor().unwrap(), cursor);
}

#[tokio::test]
async fn discard_rechecks_each_key_after_acquiring_its_lock() {
    let (origin, seen) = mock_server(|method, path, _| {
        if method == "GET" && path.starts_with("/v1/drafts?") {
            return (
                200,
                serde_json::json!({"changes":[],"next_after":"0","more":false}).to_string(),
            );
        }
        if method == "POST" && path.ends_with("/discard") {
            return (204, String::new());
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    session.client.set_draft_sync_supported(true).unwrap();
    let mut ids = Vec::new();
    for _ in 0..3 {
        let blank = session.client.recipientless_compose_draft().unwrap();
        let draft = session
            .client
            .save_compose_draft(
                blank.draft_id,
                blank.revision,
                peppy_client_core::ComposeDraftUpdate {
                    text: "draft".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        let push = session
            .client
            .pending_draft_pushes()
            .unwrap()
            .into_iter()
            .find(|push| push.draft_id == draft.draft_id)
            .unwrap();
        session
            .client
            .record_draft_push(
                push.draft_id,
                push.revision_id,
                DraftPushOutcome::Accepted {
                    branch_id: uuid::Uuid::new_v4(),
                    expires_at_ms: 4_102_444_800_000,
                    conflict: false,
                },
            )
            .unwrap();
        session
            .client
            .discard_compose_draft(draft.draft_id, draft.revision)
            .unwrap();
        ids.push(draft.draft_id);
    }
    session.client.finish_draft_bootstrap(&ids).unwrap();
    let first = session.client.pending_draft_discards().unwrap()[0];
    let lock = session.draft_push_lock(first);
    let guard = lock.lock().await;
    let worker_session = session.clone();
    let worker = tokio::spawn(async move { sync_drafts(&worker_session, false, &[]).await });
    tokio::time::timeout(
        Duration::from_secs(5),
        session.draft_discard_wait.notified(),
    )
    .await
    .unwrap();
    session.client.record_draft_discard(first).unwrap();
    drop(guard);
    worker.await.unwrap().unwrap();
    let posts: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.path.ends_with("/discard"))
        .map(|request| request.path.clone())
        .collect();
    assert_eq!(posts.len(), 2);
    assert!(!posts.iter().any(|path| path.contains(&first.to_string())));
    assert!(session.client.pending_draft_discards().unwrap().is_empty());
}
use super::*;
use crate::{
    contacts::tests::mock_server,
    tests::{fixture_at, open},
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_discarded_terminal_is_returned_before_foreground_gate() {
    use crate::draft_command_tests::{
        known_gateway, label, pending_send_input, state, synced_pending_draft,
    };
    let started = Arc::new(tokio::sync::Notify::new());
    let signal = started.clone();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let wait = Arc::new(std::sync::Mutex::new(wait));
    let (origin, seen) = mock_server(move |method, path, _| {
        if method == "GET" && path.starts_with("/v1/drafts?") {
            return (
                200,
                serde_json::json!({"changes": [], "next_after": "0", "more": false}).to_string(),
            );
        }
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            signal.notify_one();
            wait.lock().unwrap().recv().unwrap();
            return (
                410,
                serde_json::json!({"code": "draft_discarded"}).to_string(),
            );
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let mut ordered_session = open(&fixture, &fixture.binding, &[]);
    let send_wait = Arc::new(tokio::sync::Notify::new());
    ordered_session.draft_send_wait = Some(send_wait.clone());
    let session = Arc::new(ordered_session);
    session
        .client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    let gateway = known_gateway(&session);
    let (target, _, draft) = synced_pending_draft(&session);
    let draft_id = draft.id.parse().unwrap();
    session.client.finish_draft_bootstrap(&[draft_id]).unwrap();
    let worker_session = session.clone();
    let worker = tokio::spawn(async move { sync_drafts(&worker_session, false, &[]).await });
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    let send_state = state(&fixture);
    let send_label = label(&target);
    let send_input = pending_send_input(&target, &draft, &gateway);
    let send_session = session.clone();
    let send = tokio::spawn(async move {
        crate::send_draft_for_window(&send_state, &send_label, send_session, send_input).await
    });
    tokio::time::timeout(Duration::from_secs(5), send_wait.notified())
        .await
        .unwrap();
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let error = tokio::time::timeout(Duration::from_secs(10), send)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code, "draft-discarded");
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.path.ends_with("/send"))
            .count(),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_waiting_on_b_does_not_hold_a_from_foreground_send() {
    use crate::draft_command_tests::{
        known_gateway, label, pending_send_input, state, synced_pending_draft,
    };
    use std::sync::Mutex as StdMutex;
    let page = Arc::new(StdMutex::new(serde_json::json!({})));
    let response = page.clone();
    let (origin, seen) = mock_server(move |method, path, body| {
        if method == "GET" && path.starts_with("/v1/drafts?") {
            return (200, response.lock().unwrap().to_string());
        }
        if method == "PUT" && path.starts_with("/v1/drafts/") {
            return (
                200,
                serde_json::json!({
                    "branch_id": uuid::Uuid::new_v4(),
                    "revision_id": path.rsplit('/').next().unwrap(),
                    "expires_at": "2099-12-01T00:00:00Z",
                    "conflict": false, "duplicate": false
                })
                .to_string(),
            );
        }
        if method == "POST" && path.ends_with("/send") {
            let command_id =
                serde_json::from_str::<serde_json::Value>(body).unwrap()["command_id"].clone();
            return (
                200,
                serde_json::json!({"command_id": command_id, "duplicate": false}).to_string(),
            );
        }
        (404, "{}".into())
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    let gateway = known_gateway(&session);
    let (target, _, draft) = synced_pending_draft(&session);
    let a: peppy_client_core::DraftId = draft.id.parse().unwrap();
    let b = peppy_client_core::DraftId(uuid::Uuid::from_u128(u128::MAX));
    *page.lock().unwrap() = serde_json::json!({
        "changes": [
            {"kind":"branch_closed","seq":"1","draft_id":a.0,"branch_id":uuid::Uuid::new_v4(),"reason":"resolved"},
            {"kind":"branch_closed","seq":"2","draft_id":b.0,"branch_id":uuid::Uuid::new_v4(),"reason":"resolved"}
        ], "next_after":"2", "more":false
    });
    let lock_b = session.draft_push_lock(b);
    let guard_b = lock_b.lock().await;
    let worker_session = session.clone();
    let worker = tokio::spawn(async move { sync_drafts(&worker_session, false, &[]).await });
    tokio::time::timeout(Duration::from_secs(5), session.draft_page_wait.notified())
        .await
        .unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        crate::send_draft_for_window(
            &state(&fixture),
            &label(&target),
            session.clone(),
            pending_send_input(&target, &draft, &gateway),
        ),
    )
    .await
    .expect("page must release A before waiting for B")
    .unwrap();
    assert!(result.accepted);
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "PUT")
            .count(),
        1
    );
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "POST" && request.path.ends_with("/send"))
            .count(),
        1
    );
    session.cancel.cancel();
    drop(guard_b);
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn coded_policy_denial_is_not_a_transient_push() {
    let (origin, _) = mock_server(|_, _, _| {
        (
            403,
            serde_json::json!({"code": "operation_not_permitted"}).to_string(),
        )
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    session.client.set_draft_sync_supported(true).unwrap();
    session
        .save_draft(&crate::tests::input(
            "",
            "",
            "draft",
            &["+15555550100"],
            "0",
        ))
        .unwrap();
    let push = session.client.pending_draft_pushes().unwrap().remove(0);
    let error = match push_draft_revision(&session, push, 0).await {
        Err(error) => error,
        Ok(_) => panic!("policy denial must not be treated as transient"),
    };
    assert_eq!(error.code, "draft-sync-rejected");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_documented_client_rejections_are_permanent() {
    let cases = [
        (413, "draft_record_too_large", true),
        (422, "draft_invalid_request", true),
        (413, "draft_invalid_request", false),
        (422, "draft_record_too_large", false),
        (500, "draft_invalid_request", false),
    ];
    for (status, code, rejected) in cases {
        let (origin, seen) =
            mock_server(move |_, _, _| (status, serde_json::json!({ "code": code }).to_string()))
                .await;
        let fixture = fixture_at(&origin);
        let session = Arc::new(open(&fixture, &fixture.binding, &[]));
        session
            .client
            .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
            .unwrap();
        session.client.set_draft_sync_supported(true).unwrap();
        let draft = session
            .save_draft(&crate::tests::input(
                "",
                "",
                "draft",
                &["+15555550100"],
                "0",
            ))
            .unwrap();
        let push = session.client.pending_draft_pushes().unwrap().remove(0);
        let draft_id = push.draft_id;
        let outcome = push_draft_revision(&session, push, 0).await;
        assert!(
            if rejected {
                matches!(
                    outcome,
                    Ok(Some(DraftPushResult {
                        outcome: DraftPushOutcome::Rejected,
                        ..
                    }))
                )
            } else {
                matches!(
                    outcome,
                    Err(BridgeError {
                        code: "server-unavailable",
                        ..
                    })
                )
            },
            "{status} {code}"
        );
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|request| request.method == "PUT")
                .count(),
            1
        );
        let state = session.client.draft_sync_status(draft_id).unwrap().state;
        assert_eq!(
            matches!(state, peppy_client_core::DraftSyncState::Failed),
            rejected,
            "{status} {code}"
        );
        assert_eq!(draft.id, draft_id.to_string());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_draft_route_uses_the_authenticated_vault_probe() {
    let (origin, seen) = mock_server(|method, path, _| match (method, path) {
        // A router 404 is JSON but has no API error code. A plaintext 404 is classified as
        // a proxy/non-API response and must not disable draft sync.
        ("GET", "/v1/drafts?after=0&limit=2") => (404, "{}".into()),
        ("GET", "/v1/vault") => (200, "{}".into()),
        _ => (404, "{}".into()),
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));

    assert!(!sync_drafts(&session, false, &[]).await.unwrap());
    let seen = seen.lock().unwrap();
    assert!(seen.iter().any(|request| request.path == "/v1/vault"));
    assert!(seen.iter().all(|request| request.path != "/v1/gateways"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_draft_route_probe_propagates_revocation() {
    let (origin, _) = mock_server(|method, path, _| match (method, path) {
        ("GET", "/v1/drafts?after=0&limit=2") => (404, "{}".into()),
        ("GET", "/v1/vault") => (401, "{}".into()),
        _ => (404, "{}".into()),
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));

    assert_eq!(
        sync_drafts(&session, false, &[]).await.unwrap_err().code,
        "revoked"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deferred_bootstrap_page_does_not_complete_absence_reconciliation() {
    let response = serde_json::json!({
        "changes": [{
            "kind": "head",
            "seq": "1",
            "draft_id": "00000000-0000-0000-0000-000000000001",
            "branch_id": "00000000-0000-0000-0000-000000000002",
            "revision_id": "00000000-0000-0000-0000-000000000003",
            "parent_revision_id": null,
            "sealed_record": "AA",
            "attachment_ids": [],
            "expires_at": "2026-12-01T00:00:00Z"
        }],
        "next_after": "1",
        "more": true
    })
    .to_string();
    let (origin, _) = mock_server(move |method, path, _| match (method, path) {
        ("GET", "/v1/drafts?after=0&limit=2") => (200, response.clone()),
        _ => (404, "{}".into()),
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));

    sync_drafts(&session, false, &[]).await.unwrap();
    assert!(session.client.draft_bootstrap_required().unwrap());
}

#[test]
fn production_classifier_retries_transient_server_failures() {
    assert_eq!(
        classify(&Failure::Net(NetError::Status {
            status: 503,
            code: None,
        })),
        MediaOutcome::Retry
    );
}

#[test]
fn production_draft_failure_policy_records_permanent_downloads_only_for_drafts() {
    assert_eq!(
        draft_transfer_failure_direction(
            true,
            DraftTransferDirection::Download,
            &Failure::Net(NetError::Invalid),
        ),
        Some(DraftTransferDirection::Download)
    );
    assert_eq!(
        draft_transfer_failure_direction(
            false,
            DraftTransferDirection::Download,
            &Failure::Net(NetError::Invalid),
        ),
        None
    );
    assert_eq!(
        draft_transfer_failure_direction(
            true,
            DraftTransferDirection::Download,
            &Failure::Net(NetError::Status {
                status: 503,
                code: None,
            }),
        ),
        None
    );
}
