use super::*;
use crate::{
    contacts::tests::mock_server,
    credentials::{parse_credential, tests::credential_json, tests::TOKEN},
    secure_store::MemoryStore,
    tests::noop,
    tests::{fixture_at, open},
    AppState,
};
use serde_json::json;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

#[test]
fn older_vault_response_does_not_advertise_owner_events() {
    let vault: VaultResponse = serde_json::from_value(json!({
        "vault_id": "vault", "device_id": "device", "public_key_profile": {},
        "encrypted_vault_check_header": "", "profile_fingerprint": ""
    }))
    .unwrap();
    assert!(!vault.owner_only_events);
}

#[test]
fn live_batch_decision_preserves_cursor_order_and_boundaries() {
    assert_eq!(
        live_batch_decision(
            1,
            8,
            Some("4"),
            LiveBatchItem::Event {
                cursor: "5",
                envelope_bytes: 8,
            },
        ),
        LiveBatchDecision::Append
    );
    assert_eq!(
        live_batch_decision(
            1,
            8,
            Some("5"),
            LiveBatchItem::Event {
                cursor: "5",
                envelope_bytes: 8,
            },
        ),
        LiveBatchDecision::Flush
    );
    assert_eq!(
        live_batch_decision(
            WS_BATCH_FRAMES,
            8,
            Some("5"),
            LiveBatchItem::Event {
                cursor: "6",
                envelope_bytes: 8,
            },
        ),
        LiveBatchDecision::Flush
    );
    assert_eq!(
        live_batch_decision(
            1,
            WS_BATCH_BYTES - 1,
            Some("5"),
            LiveBatchItem::Event {
                cursor: "6",
                envelope_bytes: 1,
            },
        ),
        LiveBatchDecision::Flush
    );
    assert_eq!(
        live_batch_decision(1, 8, Some("5"), LiveBatchItem::Other),
        LiveBatchDecision::Flush
    );
}

#[tokio::test]
async fn deferred_frames_prioritize_cancellation_and_wakes() {
    let cancel = tokio_util::sync::CancellationToken::new();
    let repair_wake = tokio::sync::Notify::new();
    let replay_wake = tokio::sync::Notify::new();
    let mut liveness = tokio::time::interval(Duration::from_secs(3600));
    liveness.tick().await;

    cancel.cancel();
    assert_eq!(
        deferred_frame_control(&cancel, &repair_wake, &replay_wake, &mut liveness, None,),
        DeferredFrameControl::Cancelled
    );

    let cancel = tokio_util::sync::CancellationToken::new();
    repair_wake.notify_one();
    assert_eq!(
        deferred_frame_control(&cancel, &repair_wake, &replay_wake, &mut liveness, None,),
        DeferredFrameControl::Resync
    );

    replay_wake.notify_one();
    assert_eq!(
        deferred_frame_control(&cancel, &repair_wake, &replay_wake, &mut liveness, None,),
        DeferredFrameControl::Resync
    );
}

#[tokio::test]
async fn replay_catch_up_fetches_past_one_round_until_a_short_page() {
    let requests = Arc::new(AtomicUsize::new(0));
    let route_requests = requests.clone();
    let (origin, _) = mock_server(move |method, path, _| match (method, path) {
        ("GET", path) if path.starts_with("/v1/events?") => {
            let page = route_requests.fetch_add(1, Ordering::SeqCst);
            let count = if page < MAX_REPLAY_PAGES_PER_ROUND {
                100
            } else {
                1
            };
            let first = page * 100 + 1;
            let events = (first..first + count)
                .map(|cursor| json!({"cursor": cursor.to_string(), "envelope": "event"}))
                .collect::<Vec<_>>();
            (200, json!({"events": events}).to_string())
        }
        _ => (404, "{}".into()),
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));

    replay_until_caught_up(&session).await.unwrap();

    assert_eq!(
        requests.load(Ordering::SeqCst),
        MAX_REPLAY_PAGES_PER_ROUND + 1
    );
    assert_eq!(
        session.client.receive_cursor().unwrap(),
        Cursor((MAX_REPLAY_PAGES_PER_ROUND * 100 + 1) as u64)
    );
}

#[tokio::test]
async fn replay_catch_up_stops_when_a_full_round_does_not_advance_the_cursor() {
    let requests = Arc::new(AtomicUsize::new(0));
    let route_requests = requests.clone();
    let events = (1..=100)
        .map(|cursor| json!({"cursor": cursor.to_string(), "envelope": "event"}))
        .collect::<Vec<_>>();
    let response = json!({"events": events}).to_string();
    let (origin, _) = mock_server(move |method, path, _| match (method, path) {
        ("GET", path) if path.starts_with("/v1/events?") => {
            route_requests.fetch_add(1, Ordering::SeqCst);
            (200, response.clone())
        }
        _ => (404, "{}".into()),
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    for cursor in 1..=100 {
        session
            .client
            .ingest_raw(br#""event""#, Cursor(cursor))
            .unwrap();
    }

    replay_until_caught_up(&session).await.unwrap();

    assert_eq!(
        requests.load(Ordering::SeqCst),
        MAX_REPLAY_PAGES_PER_ROUND,
        "a non-advancing round must not start another replay round"
    );
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(100));
}

#[tokio::test]
async fn empty_first_page_after_restart_records_the_server_head_for_sync_currency() {
    let (origin, _) = mock_server(move |method, path, _| match (method, path) {
        ("GET", path) if path.starts_with("/v1/events?") => (
            200,
            json!({"events": [], "high_water_cursor": "0", "next_after": null}).to_string(),
        ),
        _ => (404, "{}".into()),
    })
    .await;
    let fixture = fixture_at(&origin);
    // Restart: a fresh session over the same store has no in-memory replay cut.
    drop(open(&fixture, &fixture.binding, &[]));
    let restarted = Arc::new(open(&fixture, &fixture.binding, &[]));
    restarted.set_status(|status| status.live = true);
    assert!(!restarted.sync_current().unwrap());

    replay_until_caught_up(&restarted).await.unwrap();

    assert!(restarted.sync_current().unwrap());
}

#[tokio::test]
async fn replay_page_in_flight_keeps_sync_not_current() {
    let (origin, _) = mock_server(move |method, path, _| match (method, path) {
        ("GET", path) if path.starts_with("/v1/events?") => (
            200,
            json!({"events": [], "high_water_cursor": "0", "next_after": null}).to_string(),
        ),
        _ => (404, "{}".into()),
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session.set_status(|status| status.live = true);
    replay_until_caught_up(&session).await.unwrap();
    assert!(session.sync_current().unwrap());

    let in_flight = session.replay_page_in_flight();
    assert!(!session.sync_current().unwrap());
    drop(in_flight);

    assert!(session.sync_current().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn draft_save_wake_debounces_many_saves() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let wake = session.work_wake.notified();

    for _ in 0..3 {
        schedule_draft_push(session.clone(), Duration::from_millis(10));
    }

    tokio::time::timeout(Duration::from_millis(100), wake)
        .await
        .expect("the latest save wakes draft sync");
    assert!(
        tokio::time::timeout(Duration::from_millis(25), session.work_wake.notified())
            .await
            .is_err(),
        "cancelled debounce timers must not add a second wake"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replaced_session_cancels_its_draft_save_wake() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    schedule_draft_push(session.clone(), Duration::from_millis(10));
    session.cancel.cancel();

    assert!(
        tokio::time::timeout(Duration::from_millis(50), session.work_wake.notified())
            .await
            .is_err(),
        "a cancelled session must never receive its delayed wake"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drafts_changed_frame_wakes_draft_sync_but_unknown_frame_does_not() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let mut presence_refresh_due = None;

    assert!(handle_live_hint(
        &session,
        "drafts_changed",
        &mut presence_refresh_due
    ));
    tokio::time::timeout(Duration::from_millis(25), session.work_wake.notified())
        .await
        .expect("drafts_changed wakes draft sync");

    assert!(!handle_live_hint(
        &session,
        "unknown_frame",
        &mut presence_refresh_due
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(25), session.work_wake.notified())
            .await
            .is_err(),
        "unknown frames remain ignored"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anchored_import_refuses_a_stale_server_profile_before_unlock() {
    let root = tempfile::tempdir().unwrap();
    let state = AppState::new(
        root.path().to_path_buf(),
        Arc::new(MemoryStore::default()),
        noop(),
    );
    let vault = uuid::Uuid::new_v4();
    let device = uuid::Uuid::new_v4();
    let profile = peppy_client_core::KeyProfile::new(vault, 1).unwrap();
    let key_root = peppy_crypto::derive_root_key(crate::tests::PHRASE, &profile).unwrap();
    let header = peppy_crypto::create_vault_check_header(&key_root, profile.clone()).unwrap();
    let origin = "http://127.0.0.1:9";
    let anchored = serde_json::json!({
        "version": 2,
        "origin": origin,
        "vaultId": vault.to_string(),
        "deviceId": device.to_string(),
        "deviceToken": TOKEN,
        "epochFloor": 2,
        "profileFingerprint": "a".repeat(64),
    })
    .to_string();
    let (credential, anchor) =
        crate::credentials::parse_anchored_import(anchored.as_bytes()).unwrap();
    crate::activate_anchored_import(&state, Arc::new(credential), anchor)
        .await
        .unwrap();
    let session = state.session().await.unwrap().unwrap();
    let error = crate::unlock_with(
        &state,
        &session,
        profile.clone(),
        header.clone(),
        zeroize::Zeroizing::new(crate::tests::PHRASE.to_owned()),
        "a".repeat(64),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "profile-mismatch");

    // Control: the same unlock succeeds when the import carries no anchor.
    let control_root = tempfile::tempdir().unwrap();
    let control = AppState::new(
        control_root.path().to_path_buf(),
        Arc::new(MemoryStore::default()),
        noop(),
    );
    let plain = Arc::new(
        parse_credential(&credential_json(
            origin,
            &vault.to_string(),
            &device.to_string(),
            TOKEN,
        ))
        .unwrap(),
    );
    crate::activate_import(&control, plain).await.unwrap();
    let control_session = control.session().await.unwrap().unwrap();
    crate::unlock_with(
        &control,
        &control_session,
        profile,
        header,
        zeroize::Zeroizing::new(crate::tests::PHRASE.to_owned()),
        "a".repeat(64),
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_revocation_does_not_reopen_the_same_binding() {
    let root = tempfile::tempdir().unwrap();
    let mut state = AppState::new(
        root.path().to_path_buf(),
        Arc::new(MemoryStore::default()),
        noop(),
    );
    let origin = "http://127.0.0.1:9";
    let credential = Arc::new(
        parse_credential(&credential_json(
            origin,
            &uuid::Uuid::new_v4().to_string(),
            &uuid::Uuid::new_v4().to_string(),
            TOKEN,
        ))
        .unwrap(),
    );
    crate::activate_import(&state, credential).await.unwrap();
    let session = state.session().await.unwrap().unwrap();
    let _ = session
        .snapshot(
            None,
            None,
            crate::head(),
            Some(origin.to_owned()),
            crate::notifications::NotificationPreferences::default(),
        )
        .unwrap();

    revoke(&session);
    assert!(session.is_revoked());
    assert_eq!(
        state.config().unwrap().active_binding(),
        Some(&session.binding),
    );
    assert!(state
        .session
        .lock()
        .await
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &session)));
    state.app_locked.store(false, Ordering::Release);

    assert_eq!(
        crate::finalize_snapshot(&state, &session).await.unwrap(),
        crate::SnapshotFinalization::Revoked,
    );
    let snapshot = crate::revoked_snapshot(Some(origin.to_owned()));
    assert_eq!(snapshot.connection.state, "error");
    assert_eq!(snapshot.connection.error_code, Some("revoked"));
    assert_eq!(snapshot.encryption.state, "locked");
    assert!(snapshot.gateways.is_empty());
    assert!(snapshot.conversations.is_empty());
    assert!(snapshot.notifications.is_empty());
    assert!(snapshot.draft.is_none());
    assert!(snapshot.contact_resolution.is_none());
    assert!(snapshot.contact_books.is_none());
    state.app_locked.store(true, Ordering::Release);
    assert_eq!(
        crate::finalize_snapshot(&state, &session).await.unwrap(),
        crate::SnapshotFinalization::Locked,
    );
    state.app_locked.store(false, Ordering::Release);

    let error = match state.session().await {
        Err(error) => error,
        Ok(_) => panic!("a transport-revoked binding must not reopen"),
    };
    assert_eq!(error.code, "revoked");
    state.config_path = root.path().to_path_buf();
    assert_eq!(
        crate::finalize_snapshot(&state, &session)
            .await
            .unwrap_err()
            .code,
        "host-config",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_binding_replacement_retries_after_a_revoked_session_drain_timeout() {
    let root = tempfile::tempdir().unwrap();
    let mut state = AppState::new(
        root.path().to_path_buf(),
        Arc::new(MemoryStore::default()),
        noop(),
    );
    let shutdown_timeout = state.session_drain_timeout;
    state.session_drain_timeout = Duration::from_millis(10);
    let origin = "http://127.0.0.1:9";
    let credential = Arc::new(
        parse_credential(&credential_json(
            origin,
            &uuid::Uuid::new_v4().to_string(),
            &uuid::Uuid::new_v4().to_string(),
            TOKEN,
        ))
        .unwrap(),
    );
    crate::activate_import(&state, credential.clone())
        .await
        .unwrap();
    let old = state.session().await.unwrap().unwrap();
    revoke(&old);
    assert!(drain(&old, shutdown_timeout).await);
    let (release, held) = tokio::sync::oneshot::channel();
    old.retain_workers(vec![tokio::spawn(async move {
        let _ = held.await;
    })]);

    let error = crate::activate_import(&state, credential.clone())
        .await
        .unwrap_err();
    assert_eq!(error.code, "session-draining");
    let retained = state.session.lock().await.clone().unwrap();
    assert!(Arc::ptr_eq(&retained, &old));
    assert!(retained.is_revoked());
    state.app_locked.store(false, Ordering::Release);
    assert_eq!(
        crate::finalize_snapshot(&state, &old).await.unwrap(),
        crate::SnapshotFinalization::Revoked,
    );
    let snapshot = crate::revoked_snapshot(Some(origin.to_owned()));
    assert!(snapshot.conversations.is_empty());
    assert!(snapshot.draft.is_none());

    release.send(()).unwrap();
    assert!(drain(&old, shutdown_timeout).await);
    crate::activate_import(&state, credential).await.unwrap();
    let replacement = state.session().await.unwrap().unwrap();
    assert!(!Arc::ptr_eq(&replacement, &old));
    assert!(!replacement.is_revoked());
    assert_eq!(
        crate::finalize_snapshot(&state, &old).await.unwrap(),
        crate::SnapshotFinalization::Empty,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finalization_retains_the_installed_slot_while_config_authority_is_held() {
    let root = tempfile::tempdir().unwrap();
    let state = Arc::new(AppState::new(
        root.path().to_path_buf(),
        Arc::new(MemoryStore::default()),
        noop(),
    ));
    let origin = "http://127.0.0.1:9";
    let credential = Arc::new(
        parse_credential(&credential_json(
            origin,
            &uuid::Uuid::new_v4().to_string(),
            &uuid::Uuid::new_v4().to_string(),
            TOKEN,
        ))
        .unwrap(),
    );
    crate::activate_import(&state, credential.clone())
        .await
        .unwrap();
    let session = state.session().await.unwrap().unwrap();
    session.set_status(|status| status.revoked = true);
    state.app_locked.store(false, Ordering::Release);

    let (acquired_tx, acquired_rx) = std::sync::mpsc::sync_channel(0);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(0);
    let blocking_state = state.clone();
    let blocker = std::thread::spawn(move || {
        let _guard = blocking_state.config_lock.lock().unwrap();
        acquired_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    tokio::task::spawn_blocking(move || acquired_rx.recv().unwrap())
        .await
        .unwrap();

    let finalizing = tokio::spawn({
        let state = state.clone();
        let session = session.clone();
        async move { crate::finalize_snapshot(&state, &session).await }
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if state.session.try_lock().is_err() {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("finalization did not retain the installed session slot");
    assert!(
        tokio::time::timeout(Duration::from_millis(20), state.session.lock())
            .await
            .is_err()
    );

    release_tx.send(()).unwrap();
    tokio::task::spawn_blocking(move || blocker.join().unwrap())
        .await
        .unwrap();
    assert_eq!(
        finalizing.await.unwrap().unwrap(),
        crate::SnapshotFinalization::Revoked,
    );

    crate::activate_import(&state, credential).await.unwrap();
    assert!(!Arc::ptr_eq(
        &state.session().await.unwrap().unwrap(),
        &session,
    ));
}

#[test]
fn presence_hints_coalesce_without_dropping_the_first_refresh() {
    let now = Instant::now();
    let mut due = None;
    schedule_presence_refresh(&mut due, now);
    let first = due.expect("the first presence hint schedules a refresh");
    schedule_presence_refresh(&mut due, now + Duration::from_millis(10));
    assert_eq!(due, Some(first));
    assert_eq!(first.duration_since(now), PRESENCE_REFRESH_DELAY);
}

#[test]
fn gateway_statuses_map_to_server_unavailable_only_in_sync() {
    for status in [502, 503, 504] {
        assert_eq!(
            sync_net_error(NetError::Status { status, code: None }).code,
            "server-unavailable"
        );
    }
    assert_eq!(
        sync_net_error(NetError::Status {
            status: 500,
            code: None,
        })
        .code,
        "server-rejected"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_resync_during_held_capability_negotiation_completes_the_current_open() {
    let (entered_sender, entered) = std::sync::mpsc::channel();
    let (release_sender, release) = std::sync::mpsc::channel();
    let release = Arc::new(std::sync::Mutex::new(Some(release)));
    let events = Arc::new(AtomicUsize::new(0));
    let capabilities = Arc::new(AtomicUsize::new(0));
    let capability_bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
    let route_release = release.clone();
    let route_events = events.clone();
    let route_capabilities = capabilities.clone();
    let route_capability_bodies = capability_bodies.clone();
    let (origin, _) = mock_server(move |method, path, body| match (method, path) {
            ("PUT", "/v1/devices/self/retention-capability") => {
                route_capability_bodies.lock().unwrap().push(body.to_owned());
                if route_capabilities.fetch_add(1, Ordering::SeqCst) == 0 {
                    entered_sender.send(()).unwrap();
                    route_release.lock().unwrap().take().unwrap().recv().unwrap();
                }
                (204, String::new())
            }
            ("GET", "/v1/snapshot") => (200, serde_json::json!({"high_water_cursor":"0","record_count":"0","compaction_supported":false,"compaction_active":false}).to_string()),
            ("GET", path) if path.starts_with("/v1/events") => {
                if route_events.fetch_add(1, Ordering::SeqCst) == 0 {
                    (409, serde_json::json!({"code":"resync_required"}).to_string())
                } else {
                    (200, serde_json::json!({"events":[]}).to_string())
                }
            }
            _ => (404, "{}".into()),
        }).await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let negotiating = tokio::spawn({
        let session = session.clone();
        async move { crate::attachment_retention::negotiate(&session).await }
    });
    // Deadlock guards only: the waits cover HTTP round trips and blocking
    // storage work, which can take seconds on a loaded CI runner.
    const DEADLOCK_GUARD: Duration = Duration::from_secs(10);
    tokio::time::timeout(DEADLOCK_GUARD, async {
        while entered.try_recv().is_err() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("capability negotiation never reached the held request");

    let replaying = tokio::spawn({
        let session = session.clone();
        async move { replay(&session).await }
    });
    tokio::time::timeout(DEADLOCK_GUARD, async {
        while session
            .attachment_retention_epoch
            .load(std::sync::atomic::Ordering::Acquire)
            == 0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("replay never advanced the attachment retention epoch");
    release_sender.send(()).unwrap();
    replaying.await.unwrap().unwrap();
    negotiating.await.unwrap().unwrap();
    crate::attachment_retention::reconcile_after_replay(&session, &session.generation)
        .await
        .unwrap();

    assert!(session
        .attachment_retention_negotiated
        .load(std::sync::atomic::Ordering::Acquire));
    assert!(session
        .client
        .attachment_retention_protocol_enabled()
        .unwrap());
    assert!(session
        .attachment_retention_replay_observed
        .load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(
        session
            .attachment_retention_epoch
            .load(std::sync::atomic::Ordering::Acquire),
        1
    );
    assert!(session
        .attachment_retention_ready_advertised
        .load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(capabilities.load(Ordering::Acquire), 2);
    assert!(capability_bodies.lock().unwrap()[0].contains("cleanup_ready\":false"));
    assert!(capability_bodies.lock().unwrap()[1].contains("cleanup_ready\":true"));
}

#[tokio::test]
async fn missing_history_attempt_does_not_abort_a_healthy_observation() {
    let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
    let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
    let healthy = session
        .client
        .start_history_search(uuid::Uuid::new_v4())
        .unwrap()
        .attempt_id
        .unwrap();
    let missing = uuid::Uuid::new_v4();
    session.attach_history_interest(missing, "missing");
    session.attach_history_interest(healthy, "healthy");

    observe_history_progress(&session).await.unwrap();

    assert!(session.history_attempt_token(missing).is_none());
    assert!(session.history_attempt_token(healthy).is_some());
    assert_eq!(
        session
            .client
            .history_search_status(Some(healthy))
            .unwrap()
            .attempt_id,
        Some(healthy)
    );
}

#[test]
fn replay_page_preserves_next_after_presence() {
    let missing: EventsPage = serde_json::from_str(r#"{"events":[]}"#).unwrap();
    let terminal: EventsPage = serde_json::from_str(r#"{"events":[],"next_after":null}"#).unwrap();
    let more: EventsPage = serde_json::from_str(r#"{"events":[],"next_after":"42"}"#).unwrap();

    assert!(matches!(missing.next_after, OptionalField::Missing));
    assert!(matches!(terminal.next_after, OptionalField::Present(None)));
    assert!(matches!(more.next_after, OptionalField::Present(Some(ref cursor)) if cursor == "42"));
}

#[tokio::test]
async fn replay_page_conflict_rolls_back_its_prefix_before_apply() {
    let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
    let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
    session.client.ingest_raw(b"old", Cursor(2)).unwrap();
    let records = vec![
        RawRecord {
            cursor: "1".into(),
            envelope: serde_json::from_str(r#""new""#).unwrap(),
        },
        RawRecord {
            cursor: "2".into(),
            envelope: serde_json::from_str(r#""different""#).unwrap(),
        },
    ];

    let error = ingest_page(&session, records).await.unwrap_err();

    assert_eq!(error.code, "sync-conflict");
    assert_eq!(session.client.receive_cursor().unwrap(), Cursor(0));
    assert_eq!(session.client.quarantined().unwrap().len(), 1);
    assert_eq!(
        session
            .client
            .apply_pending(MAX_APPLY_BATCH)
            .unwrap()
            .applied,
        0
    );
}
