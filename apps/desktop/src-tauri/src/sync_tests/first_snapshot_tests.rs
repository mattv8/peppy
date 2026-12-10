use super::*;

#[tokio::test]
async fn recovery_finishes_before_apply() {
    let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
    let session = Arc::new(crate::tests::open_deferred(&fixture, &fixture.binding, &[]));
    crate::tests::unlock(&session, &fixture);
    assert!(matches!(
        session.client.apply_pending(1),
        Err(peppy_client_core::Error::RecoveryPending)
    ));
    recover_decoder(&session, 1).await.unwrap();
    assert!(session.client.decoder_recovery_pending().unwrap().is_none());
    assert!(session.client.apply_pending(1).is_ok());
}

#[tokio::test]
async fn live_loop_recovers_before_network_replay() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let data = Arc::new(std::sync::OnceLock::<(String, Client)>::new());
    let server_data = data.clone();
    let (observed, mut observations) = tokio::sync::mpsc::unbounded_channel();
    let (origin, _) = crate::contacts::tests::mock_server(move |method, path, _| {
        let (vault, client) = server_data.get().unwrap();
        match (method, path) {
            ("GET", "/v1/vault") => (200, vault.clone()),
            ("GET", path) if path.starts_with("/v1/events?") => {
                observed
                    .send(client.decoder_recovery_pending().unwrap().is_none())
                    .unwrap();
                (
                    200,
                    r#"{"high_water_cursor":"0","replay_floor_cursor":"0","next_after":null,"events":[]}"#
                        .into(),
                )
            }
            _ => (404, r#"{"code":"not_found"}"#.into()),
        }
    })
    .await;
    let fixture = crate::tests::fixture_at(&origin);
    let session = Arc::new(crate::tests::open_deferred(&fixture, &fixture.binding, &[]));
    crate::tests::unlock(&session, &fixture);
    assert!(session.client.decoder_recovery_pending().unwrap().is_some());
    let vault = serde_json::json!({
        "vault_id": fixture.binding.vault_id,
        "device_id": fixture.binding.device_id,
        "public_key_profile": fixture.profile,
        "encrypted_vault_check_header": STANDARD.encode(serde_json::to_vec(&fixture.header).unwrap()),
        "profile_fingerprint": fixture.profile.fingerprint().unwrap(),
    })
    .to_string();
    assert!(data.set((vault, session.client.clone())).is_ok());
    session.mark_first_snapshot_served();
    let task = tokio::spawn(live(session.clone()));
    let recovered_before_replay = tokio::time::timeout(Duration::from_secs(5), observations.recv())
        .await
        .expect("no replay request")
        .expect("recorder closed");
    session.cancel.cancel();
    task.await.unwrap();
    assert!(
        recovered_before_replay,
        "replay started before decoder recovery"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sealed_outbox_upload_continues_during_recovery() {
    let (origin, seen) =
        crate::contacts::tests::mock_server(|method, path, _| match (method, path) {
            ("POST", "/v1/commands") => (200, "{}".into()),
            ("POST", "/v1/events") => (200, "{}".into()),
            _ => (404, r#"{"code":"unsupported"}"#.into()),
        })
        .await;
    let fixture = crate::tests::fixture_at(&origin);
    let session = Arc::new(crate::tests::open_deferred(&fixture, &fixture.binding, &[]));
    crate::tests::unlock(&session, &fixture);
    while session.client.recover_decoder_page(1).unwrap().is_some() {}
    session
        .client
        .queue_send(
            peppy_client_core::OutgoingSms {
                conversation_id: peppy_client_core::ConversationId::new(),
                recipients: vec!["+15555550101".into()],
                body: "pending".into(),
            },
            peppy_client_core::GatewayRoute::Carrier {
                gateway_device_id: peppy_client_core::DeviceId::new(),
                subscription_id: "sim-1".into(),
            },
        )
        .unwrap();
    let second = peppy_client_core::KeyProfile::new(fixture.profile.vault_id, 2).unwrap();
    let root = peppy_crypto::derive_root_key(crate::tests::PHRASE, &second).unwrap();
    let header = peppy_crypto::create_vault_check_header(&root, second.clone()).unwrap();
    session
        .client
        .unlock(&second, &header, crate::tests::PHRASE)
        .unwrap();
    assert!(session.client.decoder_recovery_pending().unwrap().is_some());
    assert!(!session.client.pending_outbox().unwrap().is_empty());
    crate::attachment_retention::negotiate(&session)
        .await
        .unwrap();
    let result = work_round(&session).await;
    assert!(matches!(result, Err(error) if error.code == "update-in-progress"));
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .any(|request| request.path == "/v1/commands"));
    assert!(session.client.pending_outbox().unwrap().is_empty());
    assert!(session.client.decoder_recovery_pending().unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn coded_outbox_rejection_leaves_envelope_queued_after_one_round() {
    let (origin, seen) =
        crate::contacts::tests::mock_server(|method, path, _| match (method, path) {
            ("POST", "/v1/commands") => (400, r#"{"code":"invalid_command"}"#.into()),
            _ => (404, r#"{"code":"unsupported"}"#.into()),
        })
        .await;
    let fixture = crate::tests::fixture_at(&origin);
    let session = Arc::new(crate::tests::open_deferred(&fixture, &fixture.binding, &[]));
    crate::tests::unlock(&session, &fixture);
    while session.client.recover_decoder_page(1).unwrap().is_some() {}
    let baseline = session.client.pending_outbox().unwrap();
    session
        .client
        .queue_send(
            peppy_client_core::OutgoingSms {
                conversation_id: peppy_client_core::ConversationId::new(),
                recipients: vec!["+15555550101".into()],
                body: "pending".into(),
            },
            peppy_client_core::GatewayRoute::Carrier {
                gateway_device_id: peppy_client_core::DeviceId::new(),
                subscription_id: "sim-1".into(),
            },
        )
        .unwrap();
    let before = crate::tests::queued_since(&session.client, &baseline);
    assert_eq!(before.len(), 1);
    crate::attachment_retention::negotiate(&session)
        .await
        .unwrap();

    work_round(&session).await.unwrap();

    // Pins current behaviour of review finding D-29; flip this assertion when the fix is authorized.
    // The rejected send stops the round, so the capability record queued before it stays too.
    let after = session.client.pending_outbox().unwrap();
    assert_eq!(after.len(), baseline.len() + before.len());
    assert!(after
        .iter()
        .any(|envelope| envelope.envelope_id == before[0].envelope_id));
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "POST" && request.path == "/v1/commands")
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_refusal_discards_only_the_registration_and_continues_outbox() {
    let (origin, seen) =
        crate::contacts::tests::mock_server(|method, path, body| match (method, path) {
            ("POST", "/v1/events")
                if serde_json::from_str::<serde_json::Value>(body)
                    .is_ok_and(|value| value["owner_only"] == true) =>
            {
                (403, r#"{"code":"owner_required"}"#.into())
            }
            ("POST", "/v1/events" | "/v1/commands") => (200, "{}".into()),
            _ => (404, r#"{"code":"unsupported"}"#.into()),
        })
        .await;
    let fixture = crate::tests::fixture_at(&origin);
    let session = Arc::new(crate::tests::open_deferred(&fixture, &fixture.binding, &[]));
    crate::tests::unlock(&session, &fixture);
    while session.client.recover_decoder_page(1).unwrap().is_some() {}
    session
        .client
        .register_network_connector(
            peppy_client_core::DeviceId::new(),
            vec!["whatsapp".into()],
            false,
        )
        .unwrap();
    session
        .client
        .queue_send(
            peppy_client_core::OutgoingSms {
                conversation_id: peppy_client_core::ConversationId::new(),
                recipients: vec!["+15555550101".into()],
                body: "pending".into(),
            },
            peppy_client_core::GatewayRoute::Carrier {
                gateway_device_id: peppy_client_core::DeviceId::new(),
                subscription_id: "sim-1".into(),
            },
        )
        .unwrap();
    crate::attachment_retention::negotiate(&session)
        .await
        .unwrap();
    work_round(&session).await.unwrap();
    assert!(session.client.pending_outbox().unwrap().is_empty());
    let seen = seen.lock().unwrap();
    assert!(seen
        .iter()
        .any(|request| request.method == "POST" && request.path == "/v1/commands"));
    assert!(seen.iter().any(|request| {
        request.method == "POST"
            && request.path == "/v1/events"
            && serde_json::from_str::<serde_json::Value>(&request.body)
                .is_ok_and(|value| value["owner_only"] == true)
    }));
}

#[tokio::test]
async fn cancelled_recovery_resumes_in_reopened_session() {
    let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
    let second = peppy_client_core::KeyProfile::new(fixture.profile.vault_id, 2).unwrap();
    let root = peppy_crypto::derive_root_key(crate::tests::PHRASE, &second).unwrap();
    let header = peppy_crypto::create_vault_check_header(&root, second.clone()).unwrap();
    {
        let session = Arc::new(crate::tests::open_deferred(&fixture, &fixture.binding, &[]));
        crate::tests::unlock(&session, &fixture);
        session
            .client
            .unlock(&second, &header, crate::tests::PHRASE)
            .unwrap();
        let mut calls = 0;
        recover_decoder_with_page_callback(&session, 1, || {
            calls += 1;
            session.cancel.cancel();
        })
        .await
        .unwrap();
        assert_eq!(calls, 1);
        assert!(session.cancel.is_cancelled());
        assert!(session.client.decoder_recovery_pending().unwrap().is_some());
    }
    let session = Arc::new(crate::tests::open_deferred(&fixture, &fixture.binding, &[]));
    crate::tests::unlock(&session, &fixture);
    session
        .client
        .unlock(&second, &header, crate::tests::PHRASE)
        .unwrap();
    recover_decoder(&session, 1).await.unwrap();
    assert!(session.client.decoder_recovery_pending().unwrap().is_none());
}

fn session() -> Arc<Session> {
    let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
    Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]))
}

/// Sealed records of an owner's book (state and contact `c1`), then the deleter's fence over that
/// book and its member for `c1`. The fixture's event key seals them, so they apply once unlocked.
fn owed_deletion_envelopes(fixture: &crate::tests::Fixture) -> Vec<peppy_client_core::Envelope> {
    use peppy_client_core::{
        DeviceId, Envelope, EnvelopeId, EnvelopePurpose, PrivatePayload, SourceSequence, VaultId,
    };
    use peppy_crypto::{derive_purpose_key, derive_root_key, encrypt, KeyPurpose};
    use serde_json::json;

    let root = derive_root_key(crate::tests::PHRASE, &fixture.profile).unwrap();
    let key = derive_purpose_key(&root, &fixture.profile, KeyPurpose::Event).unwrap();
    let owner = DeviceId::new();
    let deleter = DeviceId::new();
    let book = json!({"id": "book", "owner_device_id": owner.to_string(),
            "generation": "1", "state": "active", "region": "US"});
    let contact = json!({"id": "c1", "book_id": "book", "revision": "1",
            "display_name": "c1", "name": {"given": "c1"}, "phones": [],
            "emails": [], "addresses": []});
    let payloads = [
        (
            owner,
            1,
            PrivatePayload::ContactBookState { book: book.clone() },
        ),
        (owner, 2, PrivatePayload::ContactUpserted { book, contact }),
        (
            deleter,
            1,
            PrivatePayload::ContactBookDeleted {
                book_id: "book".into(),
                owner_device_id: owner.to_string(),
                generation: "1".into(),
                deleted_at_ms: 1000,
            },
        ),
    ];
    payloads
        .into_iter()
        .map(|(producer, sequence, payload)| {
            let mut envelope = Envelope {
                owner_only: false,
                protocol_version: 1,
                envelope_id: EnvelopeId::new(),
                command_id: None,
                vault_id: VaultId(uuid::Uuid::parse_str(&fixture.binding.vault_id).unwrap()),
                producer_device_id: producer,
                producer_sequence: SourceSequence(sequence),
                key_epoch: 1,
                crypto_suite: fixture.profile.crypto_suite,
                profile_fingerprint: fixture.profile.fingerprint().unwrap(),
                purpose: EnvelopePurpose::Event,
                route: None,
                compaction: None,
                origin_tag: None,
                ciphertext: Vec::new(),
            };
            let encrypted = encrypt(
                &key,
                &envelope.aad_bytes().unwrap(),
                &serde_json::to_vec(&payload).unwrap(),
            )
            .unwrap();
            envelope.ciphertext = [encrypted.nonce.as_slice(), &encrypted.ciphertext].concat();
            envelope
        })
        .collect()
}

#[tokio::test]
async fn owed_deletion_wakes_replay_until_head_is_observed() {
    use peppy_client_core::Cursor;

    let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
    let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
    let client = &session.client;
    client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    client.set_server_compaction_state(true, true).unwrap();
    for (index, envelope) in owed_deletion_envelopes(&fixture).iter().enumerate() {
        client.ingest(envelope, Cursor(index as u64 + 1)).unwrap();
        client.apply_pending(100).unwrap();
        if index == 1 {
            client.observe_replay_head(Cursor(2)).unwrap();
        }
    }
    assert!(client.completion_needs_replay_head().unwrap());
    wake_replay_for_owed_deletions(&session).await.unwrap();
    assert!(session.replay_wake.notified().now_or_never().is_some());
    assert!(session.replay_wake.notified().now_or_never().is_none());
    client.observe_replay_head(Cursor(3)).unwrap();
    client.apply_pending(100).unwrap();
    assert!(!client.completion_needs_replay_head().unwrap());
    wake_replay_for_owed_deletions(&session).await.unwrap();
    assert!(session.replay_wake.notified().now_or_never().is_none());
}

#[tokio::test]
async fn owed_deletion_wakes_replay_after_unlock_without_a_socket_frame() {
    use peppy_client_core::Cursor;

    let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
    let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
    let client = &session.client;
    // Locked: the records are journaled, the fence cannot apply, and nothing is owed or asked.
    for (index, envelope) in owed_deletion_envelopes(&fixture).iter().enumerate() {
        client.ingest(envelope, Cursor(index as u64 + 1)).unwrap();
    }
    drain_apply(&session, APPLY_STEPS).await.unwrap();
    wake_replay_for_owed_deletions(&session).await.unwrap();
    assert!(session.replay_wake.notified().now_or_never().is_none());

    // Unlock, then the worker's deferred pass applies the fence. No socket frame follows.
    client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    client.set_server_compaction_state(true, true).unwrap();
    apply_pass_and_wake_owed_deletions(&session).await.unwrap();
    assert!(session.replay_wake.notified().now_or_never().is_some());
    assert!(session.replay_wake.notified().now_or_never().is_none());

    // The replay that the wake starts reports the head, and the owed member is then published.
    let queued = client.pending_outbox_count().unwrap();
    client
        .observe_replay_head(client.receive_cursor().unwrap())
        .unwrap();
    drain_apply(&session, APPLY_STEPS).await.unwrap();
    assert_eq!(client.pending_outbox_count().unwrap(), queued + 1);
    assert!(!client.completion_needs_replay_head().unwrap());
}

#[tokio::test]
async fn owed_deletion_asks_once_across_repeated_socket_batches_without_a_head() {
    use peppy_client_core::Cursor;

    let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
    let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
    let client = &session.client;
    client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    client.set_server_compaction_state(true, true).unwrap();
    for (index, envelope) in owed_deletion_envelopes(&fixture).iter().enumerate() {
        client.ingest(envelope, Cursor(index as u64 + 1)).unwrap();
    }
    client.apply_pending(100).unwrap();

    // Each socket batch repeats the same unresolved need while no head arrives.
    for _ in 0..5 {
        wake_replay_for_owed_deletions(&session).await.unwrap();
    }

    assert!(session.replay_wake.notified().now_or_never().is_some());
    assert!(session.replay_wake.notified().now_or_never().is_none());
}

#[test]
fn replay_head_asks_back_off_for_an_unchanged_need() {
    let need = CompletionReplayNeed {
        replay_head: Some(4),
        gate: 9,
    };
    let start = Instant::now();
    let mut asks = ReplayHeadAsks::default();
    assert!(asks.admit(Some(need), start));
    assert!(!asks.admit(Some(need), start + Duration::from_millis(999)));
    assert!(asks.admit(Some(need), start + Duration::from_secs(1)));
    assert!(!asks.admit(Some(need), start + Duration::from_millis(2999)));
    assert!(asks.admit(Some(need), start + Duration::from_secs(3)));

    // Socket batches once a second for ten minutes ask only a handful of times.
    let mut asks = ReplayHeadAsks::default();
    let admitted = (0..600)
        .filter(|second| asks.admit(Some(need), start + Duration::from_secs(*second)))
        .count();
    assert!((2..=16).contains(&admitted), "admitted {admitted} requests");
}

#[test]
fn replay_head_asks_follow_a_changed_or_satisfied_need() {
    let start = Instant::now();
    let low = CompletionReplayNeed {
        replay_head: Some(4),
        gate: 9,
    };
    let newer_head = CompletionReplayNeed {
        replay_head: Some(7),
        gate: 9,
    };
    let higher_gate = CompletionReplayNeed {
        replay_head: Some(7),
        gate: 12,
    };
    let mut asks = ReplayHeadAsks::default();
    assert!(asks.admit(Some(low), start));
    assert!(!asks.admit(Some(low), start));
    assert!(
        asks.admit(Some(newer_head), start),
        "a newer head is a new need"
    );
    assert!(!asks.admit(Some(newer_head), start));
    assert!(
        asks.admit(Some(higher_gate), start),
        "a new gate is a new need"
    );
    assert!(
        !asks.admit(None, start),
        "a satisfied need asks for nothing"
    );
    assert!(
        asks.admit(Some(low), start),
        "satisfaction resets the backoff"
    );
}

#[tokio::test]
async fn drain_apply_finishes_pending_conversation_merge() {
    use peppy_client_core::{ConversationId, IncomingSms};
    let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
    let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, crate::tests::PHRASE)
        .unwrap();
    let first = ConversationId::new();
    let second = ConversationId::new();
    for index in 0..40 {
        session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: Some(if index % 2 == 0 { first } else { second }),
                sender_address: "+14155552671".into(),
                body: format!("message {index}"),
                provider_message_id: Some(format!("merge-{index}")),
                imported: false,
            })
            .unwrap();
    }
    assert!(drain_apply(&session, 100).await.unwrap());
    let conversations = session.client.list_conversations().unwrap();
    assert_eq!(conversations.len(), 1);
    let survivor = conversations[0].conversation_id;
    assert_eq!(
        session
            .client
            .messages_page(survivor, None, 100)
            .unwrap()
            .messages
            .len(),
        40
    );
    let source = if survivor == first { second } else { first };
    assert_eq!(
        session.client.conversation_redirect(source).unwrap(),
        Some(survivor)
    );
}

#[tokio::test]
async fn first_snapshot_served_returns_immediately() {
    let session = session();
    session.mark_first_snapshot_served();
    tokio::time::timeout(
        Duration::from_millis(100),
        session.first_snapshot_or_timeout(),
    )
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn first_snapshot_timeout_returns_without_a_window() {
    let session = session();
    let start = tokio::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(12), session.first_snapshot_or_timeout())
        .await
        .unwrap();
    assert!(start.elapsed() >= Duration::from_secs(10));
}

#[tokio::test]
async fn first_snapshot_cancel_allows_workers_to_drain() {
    let session = session();
    session.track_worker(tokio::spawn(worker(session.clone())));
    session.track_worker(tokio::spawn(live(session.clone())));
    tokio::task::yield_now().await;
    assert!(drain(&session, Duration::from_secs(1)).await);
}
