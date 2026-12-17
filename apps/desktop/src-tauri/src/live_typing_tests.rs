use super::*;
use crate::{
    session::Session,
    sync::apply_gateway_refresh,
    tests::{fixture_at, gateway, open, PHRASE},
};
use peppy_client_core::{
    RcsCapabilityState, RcsEligibility, RcsEligibilityProjection, RcsLinkStatusEvent,
};
use peppy_desktop_api::gateways::{CapabilitiesResponse, DevicesResponse};
use tokio::net::TcpListener;

const NOW_MS: i64 = 10_000;

fn inputs(session: &Session) -> RcsSnapshotInputs<'_> {
    RcsSnapshotInputs {
        client: &session.client,
        now_ms: NOW_MS,
        unlocked: true,
    }
}

fn clock() -> LiveClock {
    LiveClock {
        wall_ms: NOW_MS,
        mono_ms: 1,
    }
}

fn roster_refresh(session: &Session, device_id: &str, revoked: bool) {
    let devices: DevicesResponse = serde_json::from_value(serde_json::json!({"devices": [
        {"device_id": device_id, "role": "gateway", "revoked": revoked}
    ]}))
    .unwrap();
    let capabilities: CapabilitiesResponse =
        serde_json::from_value(serde_json::json!({"capabilities": []})).unwrap();
    apply_gateway_refresh(session, &devices, &capabilities);
}

fn install_gateway(session: &Session, device_id: &str) {
    session.set_status(|status| {
        let mut view = gateway(device_id, true, false);
        view.simulated = false;
        status.gateways = vec![view];
    });
}

fn session_with_linked_eligible_gateway() -> (crate::tests::Fixture, Session, ConversationId) {
    session_with_linked_eligible_gateway_at("http://127.0.0.1:9")
}

fn session_with_linked_eligible_gateway_at(
    origin: &str,
) -> (crate::tests::Fixture, Session, ConversationId) {
    let fixture = fixture_at(origin);
    let session = open(&fixture, &fixture.binding, &[]);
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let gateway_device_id: DeviceId = fixture.binding.device_id.parse().unwrap();
    let conversation_id = ConversationId::new();
    session
        .client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: NOW_MS,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(NOW_MS),
            },
            &[RcsEligibilityProjection {
                conversation_id,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 1,
                mapping_revision: 1,
                observed_at_ms: NOW_MS,
                gateway_device_id,
            }],
            NOW_MS,
        )
        .unwrap();
    install_gateway(&session, &fixture.binding.device_id);
    (fixture, session, conversation_id)
}

fn real_supervisor_session(origin: &str) -> (crate::tests::Fixture, Arc<Session>, ConversationId) {
    let (fixture, session, conversation_id) = session_with_linked_eligible_gateway_at(origin);
    let gateway_device_id: DeviceId = fixture.binding.device_id.parse().unwrap();
    let now_ms = wall_ms();
    session
        .client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now_ms,
                capability_revision: 2,
                feature_bits: 1,
                linked_since_ms: Some(now_ms),
            },
            &[RcsEligibilityProjection {
                conversation_id,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 1,
                mapping_revision: 2,
                observed_at_ms: now_ms,
                gateway_device_id,
            }],
            now_ms,
        )
        .unwrap();
    roster_refresh(&session, &fixture.binding.device_id, false);
    install_gateway(&session, &fixture.binding.device_id);
    (fixture, Arc::new(session), conversation_id)
}

/// Drives one actor synchronously: no thread, no socket, the test owns the message order.
struct Harness {
    actor: TypingActor,
    sealed: mpsc::Receiver<SealedFrame>,
}

/// A gateway refresh payload built from the current status, with the roster under test.
fn status_refresh(session: &Session, roster: &[&str], validated: bool) -> GatewayRefresh {
    let status = session.status.lock().unwrap();
    GatewayRefresh {
        gateways: status.gateways.clone(),
        device_role: validated.then(|| "gateway".to_owned()),
        rcs_roster_validated: validated,
        rcs_live_roster: roster.iter().map(|id| (*id).to_owned()).collect(),
        revoked_device_ids: status.revoked_device_ids.clone(),
    }
}

fn harness(session: &Arc<Session>) -> Harness {
    let (sealed_tx, sealed) = mpsc::channel(SEALED_QUEUE_LIMIT);
    let (published_tx, _published) = watch::channel(Published::default());
    Harness {
        actor: TypingActor::new(session.clone(), sealed_tx, published_tx),
        sealed,
    }
}

impl Harness {
    fn send(&mut self, cmd: Cmd) {
        self.actor.handle(cmd);
    }

    fn call<T>(&mut self, build: impl FnOnce(oneshot::Sender<T>) -> Cmd) -> T {
        let (reply, mut received) = oneshot::channel();
        self.actor.handle(build(reply));
        received.try_recv().expect("actor replied to the command")
    }

    fn send_typing(&mut self, conversation_id: ConversationId, state: TypingStateV2) -> bool {
        self.call(|reply| Cmd::SendTyping {
            conversation_id,
            state,
            reply,
        })
    }

    fn sharing(&mut self, enabled: bool) -> Result<(), ()> {
        self.call(|reply| Cmd::SetSharing { enabled, reply })
    }

    fn confirm(&mut self, mark: SealMark) -> Admission {
        self.call(|reply| Cmd::ConfirmTransmit { mark, reply })
    }

    fn next_mark(&mut self) -> SealMark {
        self.sealed
            .try_recv()
            .expect("a sealed frame was queued")
            .mark
    }
}

#[test]
fn no_roster_does_not_enable_live_typing() {
    let (_, session, _) = session_with_linked_eligible_gateway();
    let status = session.status.lock().unwrap();
    let mut state = LiveTypingState::default();
    assert_eq!(
        state
            .apply(
                &session.client,
                enable_context(&status, inputs(&session)),
                clock()
            )
            .unwrap(),
        None
    );
    assert_eq!(
        session.client.set_typing_sharing(true),
        Err(LiveError::Disabled)
    );
}

#[test]
fn resident_keys_do_not_authorize_typing_when_displayed_encryption_is_unavailable() {
    let (fixture, session, conversation) = session_with_linked_eligible_gateway();
    roster_refresh(&session, &fixture.binding.device_id, false);
    install_gateway(&session, &fixture.binding.device_id);

    session.mismatch.store(true, Ordering::Release);
    let status = session.status.lock().unwrap();
    let inputs = snapshot_inputs(&session, &status, NOW_MS);
    assert!(resolve_typing_target(&status, inputs, conversation).is_none());
    assert!(enable_context(&status, snapshot_inputs(&session, &status, NOW_MS)).is_none());
    drop(status);

    session.mismatch.store(false, Ordering::Release);
    let active_epoch = session.client.key_status().unwrap().active_epoch.unwrap();
    session.set_status(|status| {
        status.vault = Some(crate::session::VaultSummary {
            epoch: active_epoch + 1,
            fingerprint: "synthetic-fingerprint".into(),
        });
    });
    let status = session.status.lock().unwrap();
    let inputs = snapshot_inputs(&session, &status, NOW_MS);
    assert!(resolve_typing_target(&status, inputs, conversation).is_none());
    assert!(enable_context(&status, snapshot_inputs(&session, &status, NOW_MS)).is_none());
}

#[test]
fn live_request_targets_v2_endpoint_with_device_bearer() {
    let request = live_request("https://example.test", "device-token").unwrap();
    assert_eq!(request.uri(), "wss://example.test/v1/live");
    assert_eq!(
        request.headers()[tungstenite::http::header::AUTHORIZATION],
        "Bearer device-token"
    );
    assert_eq!(LiveHelloV2::new().protocol_version, 2);
}

#[test]
fn probe_failure_backoff_is_jittered_and_capped() {
    assert_eq!(LIVE_MAX_BACKOFF, Duration::from_secs(60));
    assert_eq!(next_live_backoff(LIVE_MAX_BACKOFF), LIVE_MAX_BACKOFF);
    let mut retry = LiveRetry {
        backoff: LIVE_MAX_BACKOFF,
        attempt: 1,
    };
    assert_eq!(
        retry.after_connection(crate::sync::STABLE_CONNECTION),
        Duration::from_secs(1)
    );
    assert!(live_backoff_delay(LIVE_MAX_BACKOFF) <= LIVE_MAX_BACKOFF);
}

#[tokio::test]
async fn context_wakes_respect_attempt_floor_and_cancellation() {
    let (_fixture, session, _) = session_with_linked_eligible_gateway();
    let start = tokio::time::Instant::now();
    let (clock, receiver) = watch::channel(start);
    let sleep_until = |deadline| {
        let mut receiver = receiver.clone();
        async move {
            while *receiver.borrow_and_update() < deadline {
                receiver.changed().await.unwrap();
            }
        }
    };
    let mut retry = LiveRetry {
        backoff: Duration::from_secs(30),
        attempt: 0,
    };
    for (step, delay) in [(0, 30), (1, 60)] {
        let attempt = start + Duration::from_secs(step * 5);
        assert_eq!(
            retry.after_connection(Duration::ZERO),
            Duration::from_secs(delay)
        );
        session.live_context_wake.notify_one();
        let wait = wait_or_cancel_with(
            &session,
            Duration::from_secs(delay),
            attempt,
            attempt,
            &sleep_until,
        );
        tokio::pin!(wait);
        assert!(futures_util::poll!(&mut wait).is_pending());
        clock.send_replace(attempt + Duration::from_millis(4_999));
        assert!(futures_util::poll!(&mut wait).is_pending());
        clock.send_replace(attempt + Duration::from_secs(5));
        assert_eq!(futures_util::poll!(&mut wait), std::task::Poll::Ready(true));
    }
    assert_eq!(retry.backoff, Duration::from_secs(60));
    session.cancel.cancel();
    session.live_context_wake.notify_one();
    assert!(
        !wait_or_cancel_with(
            &session,
            Duration::from_secs(30),
            start,
            start,
            &sleep_until
        )
        .await
    );
}

#[tokio::test]
async fn silent_peer_misses_the_hello_deadline() {
    let (stream, _silent_peer) = tokio::io::duplex(64);
    let mut socket =
        WebSocketStream::from_raw_socket(stream, tungstenite::protocol::Role::Client, None).await;
    let cancel = tokio_util::sync::CancellationToken::new();

    assert!(!server_hello_with_timeout(&mut socket, &cancel, Duration::from_millis(10),).await);
}

#[test]
fn disable_clears_inbound_display_state() {
    let peer = DeviceId::new();
    let conversation = ConversationId::new();
    let mut inbound = InboundTyping::default();
    inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 1,
        validation_revision: 1,
    });
    inbound.publish(
        display_outcome(peer, conversation, 1, 1, 1, 10),
        Some(LiveEnableGeneration(1)),
        clock(),
    );
    inbound.clear();
    assert!(inbound.displays.is_empty());
    assert!(inbound.peers.is_empty());
}

fn display_outcome(
    peer: DeviceId,
    conversation: ConversationId,
    generation: u64,
    token: u64,
    sequence: u64,
    deadline: u64,
) -> LiveOutcome {
    display_outcome_with_state(
        peer,
        conversation,
        generation,
        token,
        sequence,
        deadline,
        TypingStateV2::Started,
    )
}

#[allow(clippy::too_many_arguments)]
fn display_outcome_with_state(
    peer: DeviceId,
    conversation: ConversationId,
    generation: u64,
    token: u64,
    sequence: u64,
    deadline: u64,
    state: TypingStateV2,
) -> LiveOutcome {
    LiveOutcome {
        generation: LiveEnableGeneration(generation),
        session_update: None,
        reply: None,
        follow_ups: Vec::new(),
        action: Some(LiveAction::Display {
            peer_device_id: peer,
            session_token: token,
            sequence,
            conversation_id: conversation,
            participant: None,
            state,
            deadline_mono: deadline,
        }),
    }
}

#[test]
fn group_typing_remains_active_until_last_participant_expires() {
    let peer = DeviceId::new();
    let conversation = ConversationId::new();
    let mut inbound = InboundTyping::default();
    inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 1,
        validation_revision: 1,
    });
    for (participant, deadline) in [("+15550000001", 10), ("+15550000002", 20)] {
        let mut outcome = display_outcome(peer, conversation, 1, 1, 1, deadline);
        if let Some(LiveAction::Display {
            participant: member,
            ..
        }) = &mut outcome.action
        {
            *member = Some(participant.to_owned());
        }
        inbound.publish(outcome, Some(LiveEnableGeneration(1)), clock());
    }
    assert!(inbound.conversation_is_typing(conversation));
    inbound.expire(10);
    assert!(inbound.conversation_is_typing(conversation));
    inbound.expire(20);
    assert!(!inbound.conversation_is_typing(conversation));
}

#[test]
fn publication_fence_drops_stale_generation_retired_tokens_and_replayed_sequences() {
    let peer = DeviceId::new();
    let conversation = ConversationId::new();
    let mut inbound = InboundTyping::default();
    inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 2,
        validation_revision: 1,
    });
    inbound.publish(
        display_outcome(peer, conversation, 1, 2, 2, 10),
        Some(LiveEnableGeneration(2)),
        clock(),
    );
    assert!(inbound.displays.is_empty());
    inbound.publish(
        display_outcome(peer, conversation, 2, 1, 2, 10),
        Some(LiveEnableGeneration(2)),
        clock(),
    );
    assert!(inbound.displays.is_empty());
    inbound.publish(
        display_outcome(peer, conversation, 2, 2, 2, 10),
        Some(LiveEnableGeneration(2)),
        clock(),
    );
    assert_eq!(inbound.displays.len(), 1);
    inbound.publish(
        display_outcome(peer, conversation, 2, 2, 2, 11),
        Some(LiveEnableGeneration(2)),
        clock(),
    );
    assert_eq!(inbound.displays[&(conversation, None)].deadline_mono, 10);
    assert_eq!(
        inbound.displays[&(conversation, None)]
            .expires_at_ms
            .as_deref(),
        Some("10009")
    );
}

#[test]
fn typing_events_follow_the_current_composer_mapping() {
    let source = ConversationId::new();
    let moved_to = ConversationId::new();
    let binding = crate::credentials::Binding {
        origin: "https://example.test".into(),
        vault_id: "vault".into(),
        device_id: "device".into(),
    };
    let moved = crate::composer_scope::MovedScope {
        binding: binding.clone(),
        conversation: moved_to,
    };
    let source_label = format!("{}{}", crate::tray::COMPOSER_PREFIX, source);
    let target_label = format!("{}{}", crate::tray::COMPOSER_PREFIX, moved_to);

    assert_eq!(
        typing_event_targets(
            moved_to,
            &binding,
            [
                (source_label.as_str(), Some(&moved)),
                (target_label.as_str(), None),
            ],
        ),
        vec![crate::tray::MAIN.to_owned(), source_label, target_label]
    );
}

#[test]
fn clearing_an_active_display_queues_a_stopped_window_event() {
    let peer = DeviceId::new();
    let conversation = ConversationId::new();
    let mut inbound = InboundTyping::default();
    inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 1,
        validation_revision: 1,
    });
    inbound.publish(
        display_outcome(peer, conversation, 1, 1, 1, 10),
        Some(LiveEnableGeneration(1)),
        clock(),
    );
    inbound.events.clear();

    inbound.clear();

    let event = inbound.drain_events().next().unwrap();
    assert_eq!(
        serde_json::to_value(event).unwrap(),
        serde_json::json!({
            "conversationId": conversation,
            "state": "stopped"
        })
    );
}

#[test]
fn peer_replacement_clears_owned_displays_and_rejects_stale_revisions() {
    let peer = DeviceId::new();
    let conversation = ConversationId::new();
    let mut inbound = InboundTyping::default();
    assert!(inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 1,
        validation_revision: 2,
    }));
    inbound.publish(
        display_outcome(peer, conversation, 1, 1, 1, 20),
        Some(LiveEnableGeneration(1)),
        clock(),
    );
    inbound.events.clear();

    assert!(inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: Some(1),
        current_session_token: 2,
        validation_revision: 3,
    }));
    assert!(!inbound.displays.contains_key(&(conversation, None)));
    let stopped = inbound.drain_events().next().unwrap();
    assert_eq!(stopped.conversation_id, conversation);
    assert_eq!(stopped.state, TypingStateV2::Stopped);

    assert!(!inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: Some(2),
        current_session_token: 3,
        validation_revision: 3,
    }));
    assert_eq!(inbound.peers[&peer], (2, 3));
}

#[test]
fn pruned_peer_install_without_a_replaced_token_clears_fences_for_a_lower_sequence() {
    let peer = DeviceId::new();
    let conversation = ConversationId::new();
    let mut inbound = InboundTyping::default();
    assert!(inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 1,
        validation_revision: 1,
    }));
    inbound.publish(
        display_outcome(peer, conversation, 1, 1, 9, 20),
        Some(LiveEnableGeneration(1)),
        clock(),
    );
    inbound.events.clear();

    assert!(inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 2,
        validation_revision: 2,
    }));
    inbound.publish(
        display_outcome(peer, conversation, 1, 2, 1, 20),
        Some(LiveEnableGeneration(1)),
        clock(),
    );

    assert_eq!(inbound.displays[&(conversation, None)].session_token, 2);
    assert_eq!(inbound.sequences.len(), 1);
    assert_eq!(inbound.peers.len(), 1);
}

#[test]
fn repeated_pruned_peer_installs_keep_host_fences_bounded() {
    let peer = DeviceId::new();
    let mut inbound = InboundTyping::default();
    for revision in 1..=256 {
        assert!(inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: revision,
            validation_revision: revision,
        }));
        let conversation = ConversationId::new();
        inbound.publish(
            display_outcome(peer, conversation, 1, revision, 1, 20),
            Some(LiveEnableGeneration(1)),
            clock(),
        );
    }

    assert_eq!(inbound.peers.len(), 1);
    assert_eq!(inbound.sequences.len(), 1);
    assert_eq!(inbound.displays.len(), 1);
}

#[test]
fn next_display_expiry_uses_the_earliest_active_deadline() {
    let peer = DeviceId::new();
    let first = ConversationId::new();
    let second = ConversationId::new();
    let mut inbound = InboundTyping::default();
    inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 1,
        validation_revision: 1,
    });
    inbound.publish(
        display_outcome(peer, first, 1, 1, 1, 20),
        Some(LiveEnableGeneration(1)),
        clock(),
    );
    inbound.publish(
        display_outcome(peer, second, 1, 1, 2, 10),
        Some(LiveEnableGeneration(1)),
        clock(),
    );

    assert_eq!(inbound.next_deadline(), Some(10));
}

#[test]
fn emit_fence_drops_cancelled_stale_and_expired_starts() {
    let peer = DeviceId::new();
    let conversation = ConversationId::new();
    let mut inbound = InboundTyping::default();
    inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 1,
        validation_revision: 1,
    });
    inbound.publish(
        display_outcome(peer, conversation, 1, 1, 1, 10),
        Some(LiveEnableGeneration(1)),
        clock(),
    );
    assert!(
        drain_publishable_events(&mut inbound, Some(LiveEnableGeneration(2)), false, 1,).is_empty()
    );
    inbound.publish(
        display_outcome(peer, conversation, 1, 1, 2, 10),
        Some(LiveEnableGeneration(1)),
        clock(),
    );
    assert!(
        drain_publishable_events(&mut inbound, Some(LiveEnableGeneration(1)), true, 1,).is_empty()
    );
    inbound.publish(
        display_outcome(peer, conversation, 1, 1, 3, 10),
        Some(LiveEnableGeneration(1)),
        clock(),
    );
    assert!(
        drain_publishable_events(&mut inbound, Some(LiveEnableGeneration(1)), false, 10,)
            .is_empty()
    );
}

#[test]
fn expiry_and_gateway_intent_never_publish() {
    let peer = DeviceId::new();
    let conversation = ConversationId::new();
    let mut inbound = InboundTyping::default();
    inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 1,
        validation_revision: 1,
    });
    inbound.publish(
        display_outcome(peer, conversation, 1, 1, 1, 10),
        Some(LiveEnableGeneration(1)),
        clock(),
    );
    inbound.expire(10);
    assert!(inbound.displays.is_empty());
    let outcome = LiveOutcome {
        generation: LiveEnableGeneration(1),
        session_update: None,
        reply: None,
        follow_ups: Vec::new(),
        action: Some(LiveAction::GatewayTypingIntent {
            peer_device_id: peer,
            session_token: 1,
            sequence: 2,
            conversation_id: conversation,
            participant: None,
            state: TypingStateV2::Started,
            deadline_mono: 11,
        }),
    };
    inbound.publish(outcome, Some(LiveEnableGeneration(1)), clock());
    assert!(inbound.displays.is_empty());
    assert_eq!(inbound.gateway_intent_drops, 1);
}

fn upload(client: &Client) -> Vec<peppy_client_core::Envelope> {
    let pending = client.pending_outbox().unwrap();
    for envelope in &pending {
        client.ack_outbox(envelope.envelope_id).unwrap();
    }
    pending
}

fn sync(client: &Client, envelopes: &[peppy_client_core::Envelope]) {
    for (index, envelope) in envelopes.iter().enumerate() {
        let cursor = peppy_client_core::Cursor(index as u64 + 1);
        let result = client.ingest(envelope, cursor).unwrap();
        assert!(matches!(
            result,
            peppy_client_core::IngestResult::Journaled | peppy_client_core::IngestResult::Duplicate
        ));
    }
    client.apply_pending(100).unwrap();
}

#[test]
fn real_clients_complete_challenge_ack_then_publish_display() {
    use peppy_client_core::{ClientConfig, DatabaseKey, KeyProfile, VaultId};
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    use peppy_protocol::{TypingOriginV2, TypingStateV2};
    let directory = tempfile::tempdir().unwrap();
    let vault_id = VaultId::new();
    let profile = KeyProfile::new(vault_id.0, 1).unwrap();
    let root = derive_root_key(PHRASE, &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let sender_config = ClientConfig {
        database_path: directory.path().join("a.db"),
        vault_id,
        device_id: DeviceId::new(),
    };
    let receiver_config = ClientConfig {
        database_path: directory.path().join("b.db"),
        vault_id,
        device_id: DeviceId::new(),
    };
    let sender = Client::open(sender_config.clone(), DatabaseKey::new(&[7; 32]).unwrap()).unwrap();
    let receiver =
        Client::open(receiver_config.clone(), DatabaseKey::new(&[7; 32]).unwrap()).unwrap();
    for client in [&sender, &receiver] {
        client.unlock(&profile, &header, PHRASE).unwrap();
    }
    let conversation = ConversationId::new();
    sender
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: sender_config.device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: 1_000,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(1_000),
            },
            &[RcsEligibilityProjection {
                conversation_id: conversation,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 1,
                mapping_revision: 1,
                observed_at_ms: 1_000,
                gateway_device_id: sender_config.device_id,
            }],
            1_000,
        )
        .unwrap();
    sync(&receiver, &upload(&sender));

    let roster = vec![sender_config.device_id, receiver_config.device_id];
    for (client, local_executor) in [
        (&sender, LiveExecutor::CurrentGateway),
        (&receiver, LiveExecutor::None),
    ] {
        client
            .enable_live_typing(
                LiveEnableContext {
                    trusted_roster: roster.clone(),
                    local_gateway_device_id: sender_config.device_id,
                    local_executor,
                },
                LiveClock {
                    wall_ms: 1_000,
                    mono_ms: 1_000,
                },
            )
            .unwrap();
    }
    let first = sender
        .seal_typing_signal_v2(
            conversation,
            sender_config.device_id,
            TypingOriginV2::GoogleContact,
            None,
            TypingStateV2::Started,
            LiveClock {
                wall_ms: 1_001,
                mono_ms: 1_001,
            },
        )
        .unwrap()
        .unwrap();
    let mut inbound = InboundTyping::default();
    let challenge = process_inbound_frame(
        &receiver,
        &mut inbound,
        &serde_json::to_string(&first.signal).unwrap(),
        Some(LiveEnableGeneration(1)),
        LiveClock {
            wall_ms: 1_001,
            mono_ms: 1_001,
        },
    )
    .unwrap()
    .unwrap();
    let challenge_clock = LiveClock {
        wall_ms: 1_002,
        mono_ms: 1_002,
    };
    let outcome = sender
        .open_typing_signal_v2_json(&challenge, challenge_clock)
        .unwrap();
    assert_eq!(outcome.follow_ups.len(), 1);
    assert!(InboundTyping::default()
        .publish(
            outcome.clone(),
            Some(LiveEnableGeneration(2)),
            challenge_clock
        )
        .is_none());
    let (_fixture, session, _) = real_supervisor_session("http://127.0.0.1:9");
    let suspend = Arc::new(TestSuspendClock::new());
    session.live_typing.install_suspend_clock(suspend.clone());
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    suspend.set(LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_secs(2));
    let suspended = h.actor.publish_inbound(outcome.clone(), challenge_clock);
    assert!(suspended.suspended);
    assert!(suspended.wire.is_none());
    assert!(suspended.follow_ups.is_empty());
    let frames = InboundTyping::default()
        .publish(outcome, Some(LiveEnableGeneration(1)), challenge_clock)
        .unwrap();
    let frames: Vec<_> = std::iter::once(frames.reply)
        .chain(frames.follow_ups)
        .collect();
    assert_eq!(frames.len(), 2, "ack must be followed by the active start");
    let ack = &frames[0];
    assert_eq!(
        process_inbound_frame(
            &receiver,
            &mut inbound,
            ack,
            Some(LiveEnableGeneration(1)),
            LiveClock {
                wall_ms: 1_003,
                mono_ms: 1_003,
            },
        ),
        Ok(None)
    );
    assert_eq!(
        process_inbound_frame(
            &receiver,
            &mut inbound,
            &frames[1],
            Some(LiveEnableGeneration(1)),
            LiveClock {
                wall_ms: 1_003,
                mono_ms: 1_003,
            },
        ),
        Ok(None)
    );
    assert!(inbound.displays.contains_key(&(conversation, None)));
    let second = sender
        .seal_typing_signal_v2(
            conversation,
            sender_config.device_id,
            TypingOriginV2::GoogleContact,
            None,
            TypingStateV2::Started,
            LiveClock {
                wall_ms: 4_001,
                mono_ms: 4_001,
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        process_inbound_frame(
            &receiver,
            &mut inbound,
            &serde_json::to_string(&second.signal).unwrap(),
            Some(LiveEnableGeneration(1)),
            LiveClock {
                wall_ms: 4_001,
                mono_ms: 4_001,
            },
        ),
        Ok(None)
    );
    assert!(inbound.displays.contains_key(&(conversation, None)));
}

#[test]
fn host_clock_uses_one_monotonic_origin() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open(&fixture, &fixture.binding, &[]);
    let first = session.live_typing.clock();
    std::thread::sleep(Duration::from_millis(2));
    let second = session.live_typing.clock();

    assert!(second.mono_ms > first.mono_ms);
}

#[test]
fn suspend_detector_retires_on_wall_or_monotonic_gap() {
    let mono = Instant::now();
    let wall = SystemTime::now();
    assert!(suspend_detected(
        (mono, wall),
        (
            mono + LIVE_SUSPEND_TICK,
            wall + LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_millis(1)
        ),
    ));
    assert!(suspend_detected(
        (mono, wall),
        (
            mono + LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_millis(1),
            wall + LIVE_SUSPEND_TICK
        ),
    ));
    assert!(!suspend_detected(
        (mono, wall),
        (mono + LIVE_SUSPEND_TICK, wall + LIVE_SUSPEND_TICK),
    ));
}

#[test]
fn socket_up_enables_and_socket_down_retires_with_a_new_generation_on_reconnect() {
    let (_, session, _) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    let first = h.actor.state.generation();
    assert!(first.is_some());
    h.send(Cmd::SocketDown);
    assert_eq!(h.actor.state.generation(), None);
    assert_eq!(
        session.client.set_typing_sharing(true),
        Err(LiveError::Disabled)
    );
    h.send(Cmd::SocketUp);
    assert_ne!(first, h.actor.state.generation());
}

#[test]
fn repeated_unstable_connections_escalate_backoff_without_waiting() {
    let mut retry = LiveRetry::default();
    let observed: Vec<_> = (0..7)
        .map(|_| retry.after_connection(Duration::ZERO))
        .collect();
    assert_eq!(observed, [1, 2, 4, 8, 16, 32, 60].map(Duration::from_secs));
}

#[test]
fn disconnected_time_does_not_make_an_unstable_connection_stable() {
    #[derive(Default)]
    struct FakeClock(Duration);

    impl FakeClock {
        fn now(&self) -> Duration {
            self.0
        }

        fn advance(&mut self, duration: Duration) {
            self.0 += duration;
        }
    }

    let mut retry = LiveRetry::default();
    let mut clock = FakeClock::default();
    let first_connected_at = clock.now();
    clock.advance(Duration::from_millis(1));
    assert_eq!(
        retry.after_connection(clock.now() - first_connected_at),
        Duration::from_secs(1)
    );

    clock.advance(Duration::from_secs(64));
    let second_connected_at = clock.now();
    clock.advance(Duration::from_millis(1));
    assert_eq!(
        retry.after_connection(clock.now() - second_connected_at),
        Duration::from_secs(2)
    );
}

#[test]
fn a_stable_connection_resets_the_current_retry_immediately() {
    let mut retry = LiveRetry::default();
    for _ in 0..10 {
        retry.after_connection(Duration::ZERO);
    }

    assert_eq!(
        retry.after_connection(crate::sync::STABLE_CONNECTION),
        Duration::from_secs(1)
    );
    assert_eq!(
        retry.after_connection(Duration::ZERO),
        Duration::from_secs(1)
    );
}

#[test]
fn ineligible_conversation_has_no_target() {
    let (_, session, _) = session_with_linked_eligible_gateway();
    let status = session.status.lock().unwrap();
    assert!(resolve_typing_target(&status, inputs(&session), ConversationId::new()).is_none());
}

#[tokio::test]
async fn coalesced_devices_only_refresh_keeps_pending_capabilities() {
    use axum::{routing::get, Json, Router};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fixture = crate::tests::fixture_at(&format!("http://{}", listener.local_addr().unwrap()));
    let peer = uuid::Uuid::new_v4().to_string();
    let devices = serde_json::json!({"devices": [
        {"device_id": fixture.binding.device_id, "role": "device", "revoked": false},
        {"device_id": peer, "role": "gateway", "revoked": false}
    ]});
    let capabilities = serde_json::json!({"capabilities": [{
        "device_id": peer, "simulator": false,
        "capabilities": {"sims": [{"subscription_id": "sim", "sms": "available", "mms": "unavailable"}]}
    }]});
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/v1/devices",
            get(move || {
                let devices = devices.clone();
                async move { Json(devices) }
            }),
        )
        .route(
            "/v1/capabilities",
            get(move || {
                let first = calls.fetch_add(1, Ordering::SeqCst) == 0;
                let capabilities = capabilities.clone();
                async move {
                    if first {
                        (axum::http::StatusCode::OK, Json(capabilities))
                    } else {
                        (
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({})),
                        )
                    }
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
    let (sender, _receiver) = mpsc::unbounded_channel();
    session.live_typing.install(sender);
    crate::sync::refresh_gateways(&session).await.unwrap();
    assert!(crate::sync::refresh_gateways(&session).await.is_err());
    let pending = session.live_typing.take_refresh().unwrap();
    assert!(pending.superseded);
    assert!(pending
        .refresh
        .gateways
        .iter()
        .any(|view| view.id == peer && view.supports_sms));
    server.abort();
}

#[test]
fn gateway_refresh_roster_enables_live_typing() {
    let (fixture, session, _) = session_with_linked_eligible_gateway();
    roster_refresh(&session, &fixture.binding.device_id, false);
    install_gateway(&session, &fixture.binding.device_id);
    let status = session.status.lock().unwrap();
    let context = enable_context(&status, inputs(&session)).unwrap();
    assert_eq!(
        context.local_executor,
        peppy_client_core::LiveExecutor::None
    );
    assert_eq!(context.trusted_roster.len(), 1);
    let generation = LiveTypingState::default()
        .apply(&session.client, Some(context), clock())
        .unwrap();
    assert!(generation.is_some());
}

#[test]
fn revocation_disables_live_typing() {
    let (fixture, session, _) = session_with_linked_eligible_gateway();
    roster_refresh(&session, &fixture.binding.device_id, false);
    install_gateway(&session, &fixture.binding.device_id);
    let mut state = LiveTypingState::default();
    let context = {
        let status = session.status.lock().unwrap();
        enable_context(&status, inputs(&session))
    };
    state.apply(&session.client, context, clock()).unwrap();
    roster_refresh(&session, &fixture.binding.device_id, true);
    let context = {
        let status = session.status.lock().unwrap();
        enable_context(&status, inputs(&session))
    };
    state.apply(&session.client, context, clock()).unwrap();
    assert_eq!(state.generation(), None);
    assert_eq!(
        session.client.set_typing_sharing(true),
        Err(LiveError::Disabled)
    );
}

#[test]
fn roster_change_creates_a_new_generation() {
    let (fixture, session, _) = session_with_linked_eligible_gateway();
    roster_refresh(&session, &fixture.binding.device_id, false);
    install_gateway(&session, &fixture.binding.device_id);
    let mut state = LiveTypingState::default();
    let first = {
        let status = session.status.lock().unwrap();
        state.apply(
            &session.client,
            enable_context(&status, inputs(&session)),
            clock(),
        )
    }
    .unwrap()
    .unwrap();
    session.set_status(|status| status.rcs_live_roster.push(DeviceId::new().to_string()));
    let second = {
        let status = session.status.lock().unwrap();
        state.apply(
            &session.client,
            enable_context(&status, inputs(&session)),
            clock(),
        )
    }
    .unwrap()
    .unwrap();
    assert_ne!(first, second);
}

#[test]
fn sealed_start_is_rejected_after_gateway_revocation() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let mark = h.next_mark();

    h.send(Cmd::GatewayRefresh(status_refresh(&session, &[], false)));

    assert_eq!(h.confirm(mark), Admission::Rejected);
    assert_eq!(
        session.client.set_typing_sharing(true),
        Err(LiveError::Disabled)
    );
}

#[test]
fn gateway_round_trip_converges_core_and_host_generations() {
    let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let gateway_id = fixture.binding.device_id.clone();
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    let first = h.actor.state.generation();

    let other = DeviceId::new().to_string();
    h.send(Cmd::GatewayRefresh(status_refresh(
        &session,
        &[other.as_str()],
        true,
    )));
    assert_eq!(h.actor.state.generation(), None);
    assert_eq!(
        session.client.set_typing_sharing(true),
        Err(LiveError::Disabled)
    );

    h.send(Cmd::GatewayRefresh(status_refresh(
        &session,
        &[gateway_id.as_str()],
        true,
    )));
    assert!(h.actor.state.generation().is_some());
    assert_ne!(first, h.actor.state.generation());

    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let mark = h.next_mark();
    assert_eq!(mark.seq, h.actor.enabled_seq);
    assert_eq!(h.confirm(mark), Admission::Transmit);
}

#[test]
fn pre_off_stop_is_admitted_and_post_off_frames_seal_nothing() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let start = h.next_mark();
    assert!(h.send_typing(conversation, TypingStateV2::Stopped));
    let stop = h.next_mark();

    assert_eq!(h.sharing(false), Ok(()));
    assert_eq!(h.confirm(stop), Admission::Transmit);
    assert_eq!(h.confirm(start), Admission::Rejected);
    assert!(!h.send_typing(conversation, TypingStateV2::Started));
    assert!(!h.send_typing(conversation, TypingStateV2::Stopped));
    assert!(h.sealed.try_recv().is_err());
}

#[test]
fn off_then_on_does_not_admit_a_start_sealed_before_the_off() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let start = h.next_mark();

    assert_eq!(h.sharing(false), Ok(()));
    assert_eq!(h.sharing(true), Ok(()));

    assert_eq!(h.confirm(start), Admission::Rejected);
}

#[test]
fn sharing_update_while_disabled_commits_the_preference() {
    let (_fixture, session, _) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    assert_eq!(h.sharing(false), Ok(()));
    assert!(!h.actor.sharing);
    assert_eq!(h.actor.sharing_epoch, 1);
    assert_eq!(h.sharing(true), Ok(()));
    assert!(h.actor.sharing);
}

#[test]
fn sharing_update_with_a_store_error_commits_nothing() {
    let (_fixture, session, _) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    let client = session.client.clone();
    let poisoned = std::thread::spawn(move || {
        let _store = client.hold_store_lock_for_test().unwrap();
        panic!("poisons the synthetic store for this test");
    })
    .join();
    assert!(poisoned.is_err());

    assert_eq!(h.sharing(false), Err(()));
    assert!(h.actor.sharing);
    assert_eq!(h.actor.sharing_epoch, 0);
}

#[test]
fn clock_gap_before_confirm_retires_and_rejects_the_queued_start() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let clock = Arc::new(TestSuspendClock::new());
    session.live_typing.install_suspend_clock(clock.clone());
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let mark = h.next_mark();

    clock.set(LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_secs(2));

    assert_eq!(h.confirm(mark), Admission::Suspended);
    assert_eq!(
        session.client.set_typing_sharing(true),
        Err(LiveError::Disabled)
    );
}

#[test]
fn clock_gap_before_inbound_withholds_started_and_retires_the_display() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let suspend = Arc::new(TestSuspendClock::new());
    session.live_typing.install_suspend_clock(suspend.clone());
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    let generation = h.actor.state.generation().unwrap().0;
    let peer = DeviceId::new();
    h.actor.inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 1,
        validation_revision: 1,
    });
    let first = h.actor.publish_inbound(
        display_outcome(peer, conversation, generation, 1, 1, 20_000),
        clock(),
    );
    assert!(!first.suspended);
    assert!(h.actor.inbound.displays.contains_key(&(conversation, None)));

    suspend.set(LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_secs(2));
    let started = h.actor.publish_inbound(
        display_outcome(peer, conversation, generation, 1, 2, 20_000),
        clock(),
    );
    assert!(started.suspended);
    assert!(!h.actor.inbound.displays.contains_key(&(conversation, None)));
    assert_eq!(
        session.client.set_typing_sharing(true),
        Err(LiveError::Disabled)
    );
}

#[test]
fn socket_close_clears_active_display_before_resetting_counts() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    let generation = h.actor.state.generation().unwrap().0;
    let peer = DeviceId::new();
    h.actor.inbound.update_peer(PeerSessionUpdate {
        peer_device_id: peer,
        replaced_session_token: None,
        current_session_token: 1,
        validation_revision: 1,
    });
    h.actor.inbound.publish(
        display_outcome(peer, conversation, generation, 1, 1, 20_000),
        Some(LiveEnableGeneration(generation)),
        clock(),
    );
    assert!(h.actor.inbound.displays.contains_key(&(conversation, None)));
    h.actor.counts.displays = 7;
    h.send(Cmd::SocketClosed);
    assert!(h.actor.inbound.displays.is_empty());
    assert!(h.actor.inbound.events.is_empty());
    assert!(h.actor.stopped_emitted_with_counts_open);
    assert_eq!(h.actor.counts.displays, 0);
    assert!(!h.actor.counts_open);
}

#[test]
fn mismatch_before_confirm_rejects_a_queued_start() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let mark = h.next_mark();

    session.set_mismatch(true);

    assert_eq!(h.confirm(mark), Admission::Rejected);
}

#[test]
fn server_ahead_status_before_confirm_rejects_a_queued_start() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let mark = h.next_mark();
    let active_epoch = session.client.key_status().unwrap().active_epoch.unwrap();

    session.set_security_status(|status| {
        status.vault = Some(crate::session::VaultSummary {
            epoch: active_epoch + 1,
            fingerprint: "synthetic-fingerprint".into(),
        });
    });

    assert_eq!(h.confirm(mark), Admission::Rejected);
}

#[test]
fn cancellation_before_confirm_rejects_queued_frames() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let start = h.next_mark();
    assert!(h.send_typing(conversation, TypingStateV2::Stopped));
    let stop = h.next_mark();

    session.cancel.cancel();

    assert_eq!(h.confirm(start), Admission::Rejected);
    assert_eq!(h.confirm(stop), Admission::Rejected);
}

#[test]
fn valid_start_and_queued_stop_are_admitted_in_order() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let start = h.next_mark();
    assert_eq!(h.confirm(start), Admission::Transmit);
    assert!(h.send_typing(conversation, TypingStateV2::Stopped));
    let stop = h.next_mark();
    assert_eq!(h.confirm(stop), Admission::Transmit);
}

#[test]
fn send_without_an_eligible_target_produces_no_frame() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);

    assert!(!h.send_typing(ConversationId::new(), TypingStateV2::Started));
    assert!(h.sealed.try_recv().is_err());
}

#[test]
fn disconnected_send_is_dropped_without_replay() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let mut h = harness(&session);

    assert!(!h.send_typing(conversation, TypingStateV2::Started));
    assert!(h.sealed.try_recv().is_err());
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    assert!(h.sealed.try_recv().is_ok());
}

/// Gateway refreshes are applied by the actor, so tests wait for the applied status instead of
/// reading it right after `roster_refresh`.
async fn wait_for_status(session: &Session, ready: impl Fn(&NetStatus) -> bool) {
    timeout(Duration::from_secs(1), async {
        loop {
            let done = {
                let status = session.status.lock().unwrap();
                ready(&status)
            };
            if done {
                return;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("gateway refresh was not applied")
}

async fn wait_for_live_enabled(session: &Session, expected: bool) {
    timeout(Duration::from_secs(1), async {
        loop {
            let enabled = session.client.set_typing_sharing(true).is_ok();
            if enabled == expected {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for live typing enabled={expected}"));
}

#[tokio::test]
async fn stalled_transport_io_yields_to_cancel_and_drains() {
    let (stream, _peer_that_stops_reading) = tokio::io::duplex(1);
    let socket =
        WebSocketStream::from_raw_socket(stream, tungstenite::protocol::Role::Client, None).await;
    let cancel = tokio_util::sync::CancellationToken::new();
    let task_cancel = cancel.clone();
    let task = tokio::spawn(async move {
        let mut socket = socket;
        bounded_send(
            &mut socket,
            &task_cancel,
            Message::Text("x".repeat(LIVE_MAX_FRAME).into()),
        )
        .await
    });

    sleep(Duration::from_millis(10)).await;
    cancel.cancel();
    let sent = timeout(Duration::from_millis(200), task)
        .await
        .expect("stalled transport did not drain after cancellation")
        .unwrap();
    assert!(!sent);
}

#[tokio::test(flavor = "current_thread")]
async fn store_contention_keeps_runtime_and_cancellation_live_without_publication() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    start(session.clone());
    let store_client = session.client.clone();
    let (held, reached) = std::sync::mpsc::channel();
    let (release, unblock) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let store_lock = store_client.hold_store_lock_for_test().unwrap();
        held.send(()).unwrap();
        let _ = unblock.recv_timeout(Duration::from_secs(5));
        drop(store_lock);
    });
    reached.recv().unwrap();

    let sending_session = session.clone();
    let sending = tokio::spawn(async move {
        request_send_typing(&sending_session, conversation, TypingStateV2::Started).await
    });

    let heartbeat_started = Instant::now();
    timeout(Duration::from_millis(30), async {
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("Store contention blocked the current-thread runtime");
    assert!(heartbeat_started.elapsed() < Duration::from_millis(100));

    session.cancel.cancel();
    let sent = timeout(Duration::from_millis(200), sending)
        .await
        .expect("typing command ignored cancellation while the Store was held")
        .unwrap();
    assert!(!sent);
    let _ = release.send(());
    holder.join().unwrap();
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

async fn accept_live_peer(listener: &TcpListener) -> WebSocketStream<tokio::net::TcpStream> {
    let (stream, _) = listener.accept().await.unwrap();
    tokio_tungstenite::accept_async(stream).await.unwrap()
}

async fn send_server_hello(socket: &mut WebSocketStream<tokio::net::TcpStream>) {
    socket
        .send(Message::Text(
            serde_json::to_string(&LiveHelloV2::new()).unwrap().into(),
        ))
        .await
        .unwrap();
}

async fn started_with_test_suspend_clock() -> (
    Arc<Session>,
    ConversationId,
    Arc<TestSuspendClock>,
    WebSocketStream<tokio::net::TcpStream>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (_fixture, session, conversation) = real_supervisor_session(&origin);
    let clock = Arc::new(TestSuspendClock::new());
    session.live_typing.install_suspend_clock(clock.clone());
    start(session.clone());
    let mut peer = accept_live_peer(&listener).await;
    send_server_hello(&mut peer).await;
    wait_for_live_enabled(&session, true).await;
    (session, conversation, clock, peer)
}

async fn send_frequent_traffic(
    peer: &mut WebSocketStream<tokio::net::TcpStream>,
    clock: &TestSuspendClock,
) {
    for second in 1..=10 {
        clock.set(Duration::from_secs(second));
        peer.send(Message::Ping(Vec::new().into())).await.unwrap();
        sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn frequent_socket_traffic_does_not_defer_or_trigger_suspend_retirement() {
    let (session, _, clock, mut peer) = started_with_test_suspend_clock().await;

    send_frequent_traffic(&mut peer, &clock).await;

    assert!(
        clock.sample_count() >= 3,
        "socket traffic deferred periodic suspend observations"
    );
    assert!(session.client.set_typing_sharing(true).is_ok());
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn idle_after_frequent_traffic_does_not_false_retire_a_consistent_clock() {
    let (session, _, clock, mut peer) = started_with_test_suspend_clock().await;
    send_frequent_traffic(&mut peer, &clock).await;

    clock.set(Duration::from_secs(12));
    sleep(LIVE_SUSPEND_TICK + Duration::from_millis(5)).await;

    assert!(session.client.set_typing_sharing(true).is_ok());
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn suspend_gap_retires_before_a_ready_outbound_frame_is_transmitted() {
    let (session, conversation, clock, mut peer) = started_with_test_suspend_clock().await;
    clock.set(Duration::from_secs(1));
    sleep(LIVE_SUSPEND_TICK + Duration::from_millis(2)).await;
    clock.set(LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_secs(2));

    assert!(request_send_typing(&session, conversation, TypingStateV2::Started).await);

    match timeout(Duration::from_millis(100), peer.next()).await {
        Err(_) => {}
        Ok(Some(Ok(Message::Text(_)))) => panic!("post-resume frame crossed the suspend fence"),
        Ok(_) => {}
    }
    timeout(Duration::from_millis(100), async {
        while session.client.set_typing_sharing(true).is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("suspend gap did not retire the live generation");
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn supervisor_negotiation_failures_escalate_backoff_without_resetting() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (_, session, _) = real_supervisor_session(&origin);
    start(session.clone());
    let mut peer = accept_live_peer(&listener).await;
    for base in [
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(4),
    ] {
        peer.send(Message::Text("{}".into())).await.unwrap();
        let rejected_at = Instant::now();
        let (stream, _) = timeout(base * 2 + Duration::from_secs(6), listener.accept())
            .await
            .expect("supervisor did not retry after rejected hello")
            .unwrap();
        let delay = rejected_at.elapsed();
        assert!(
            delay
                >= base
                    .max(Duration::from_secs(5))
                    .saturating_sub(Duration::from_millis(100)),
            "retry {delay:?} was below the {base:?} backoff"
        );
        assert!(
            delay <= (base + base / 4).max(Duration::from_secs(5)) + Duration::from_millis(500),
            "retry {delay:?} exceeded the 25% jitter bound for {base:?}"
        );
        peer = tokio_tungstenite::accept_async(stream).await.unwrap();
    }

    send_server_hello(&mut peer).await;
    wait_for_live_enabled(&session, true).await;
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn accepted_hello_then_immediate_close_retains_reconnect_backoff() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (_, session, _) = real_supervisor_session(&origin);
    start(session.clone());
    let mut peer = accept_live_peer(&listener).await;
    send_server_hello(&mut peer).await;

    let closed_at = Instant::now();
    drop(peer);
    let (stream, _) = timeout(Duration::from_secs(7), listener.accept())
        .await
        .expect("supervisor did not reconnect after an unstable hello")
        .unwrap();
    assert!(
        closed_at.elapsed() >= Duration::from_secs(1).saturating_sub(Duration::from_millis(50)),
        "the first unstable reconnect did not use the initial backoff"
    );
    drop(stream);
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn supervisor_socket_loss_reconnects_with_a_new_generation() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (fixture, session, conversation_id) = real_supervisor_session(&origin);
    let gateway: DeviceId = fixture.binding.device_id.parse().unwrap();
    start(session.clone());

    let mut first_peer = accept_live_peer(&listener).await;
    send_server_hello(&mut first_peer).await;
    wait_for_live_enabled(&session, true).await;
    let first_generation = session
        .client
        .seal_typing_signal_v2(
            conversation_id,
            gateway,
            peppy_protocol::TypingOriginV2::VaultDevice,
            None,
            peppy_protocol::TypingStateV2::Started,
            session.live_typing.clock(),
        )
        .unwrap()
        .unwrap()
        .generation;
    drop(first_peer);
    wait_for_live_enabled(&session, false).await;

    let mut second_peer = timeout(Duration::from_secs(7), accept_live_peer(&listener))
        .await
        .expect("supervisor did not reconnect after socket loss");
    send_server_hello(&mut second_peer).await;
    wait_for_live_enabled(&session, true).await;
    let second_generation = session
        .client
        .seal_typing_signal_v2(
            conversation_id,
            gateway,
            peppy_protocol::TypingOriginV2::VaultDevice,
            None,
            peppy_protocol::TypingStateV2::Started,
            session.live_typing.clock(),
        )
        .unwrap()
        .unwrap()
        .generation;
    assert_ne!(first_generation, second_generation);

    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

async fn queue_sealed_for_test(session: &Session, json: String) -> bool {
    ask(session, |reply| Cmd::QueueSealedForTest { json, reply })
        .await
        .unwrap_or(false)
}

#[tokio::test]
async fn supervisor_session_drain_cancels_a_stalled_tcp_write() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (fixture, session, conversation_id) = real_supervisor_session(&origin);
    start(session.clone());

    let mut stalled_peer = accept_live_peer(&listener).await;
    send_server_hello(&mut stalled_peer).await;
    wait_for_live_enabled(&session, true).await;

    let outbound = session
        .client
        .seal_typing_signal_v2(
            conversation_id,
            fixture.binding.device_id.parse().unwrap(),
            peppy_protocol::TypingOriginV2::VaultDevice,
            None,
            peppy_protocol::TypingStateV2::Started,
            session.live_typing.clock(),
        )
        .unwrap()
        .unwrap();
    let mut payload = serde_json::to_string(&outbound.signal).unwrap();
    payload.push_str(&" ".repeat(LIVE_MAX_FRAME - payload.len()));
    let accepted = timeout(Duration::from_secs(5), async {
        let mut accepted = 0usize;
        loop {
            if queue_sealed_for_test(&session, payload.clone()).await {
                accepted += 1;
                assert!(accepted < 1_024, "TCP peer never applied backpressure");
                tokio::task::yield_now().await;
                continue;
            }
            sleep(Duration::from_millis(100)).await;
            if queue_sealed_for_test(&session, payload.clone()).await {
                accepted += 1;
                continue;
            }
            if accepted >= 4 {
                return accepted;
            }
        }
    })
    .await
    .expect("failed to fill the stalled peer receive window");
    assert!(accepted >= 4);
    assert!(session.client.set_typing_sharing(true).is_ok());

    assert!(crate::sync::drain(&session, Duration::from_millis(300)).await);
    assert_eq!(
        session.client.set_typing_sharing(true),
        Err(LiveError::Disabled)
    );
    drop(stalled_peer);
}

#[tokio::test]
async fn supervisor_retires_and_reenables_after_roster_refresh() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (fixture, session, conversation_id) = session_with_linked_eligible_gateway_at(&origin);
    let gateway_device_id: DeviceId = fixture.binding.device_id.parse().unwrap();
    let now_ms = wall_ms();
    session
        .client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now_ms,
                capability_revision: 2,
                feature_bits: 1,
                linked_since_ms: Some(now_ms),
            },
            &[RcsEligibilityProjection {
                conversation_id,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 1,
                mapping_revision: 2,
                observed_at_ms: now_ms,
                gateway_device_id,
            }],
            now_ms,
        )
        .unwrap();
    roster_refresh(&session, &fixture.binding.device_id, false);
    install_gateway(&session, &fixture.binding.device_id);
    let session = Arc::new(session);

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::Text(
                serde_json::to_string(&LiveHelloV2::new()).unwrap().into(),
            ))
            .await
            .unwrap();
        while socket.next().await.is_some() {}
    });
    start(session.clone());

    wait_for_live_enabled(&session, true).await;
    roster_refresh(&session, &fixture.binding.device_id, true);
    wait_for_status(&session, |status| !status.rcs_roster_validated).await;
    wait_for_live_enabled(&session, false).await;
    roster_refresh(&session, &fixture.binding.device_id, false);
    wait_for_status(&session, |status| status.rcs_roster_validated).await;
    install_gateway(&session, &fixture.binding.device_id);
    session.notify_live_context_changed();
    wait_for_live_enabled(&session, true).await;

    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    server.abort();
}

#[tokio::test]
async fn cancellation_wakes_supervisor_wait_without_enabling() {
    let (_, session, _) = session_with_linked_eligible_gateway();
    session.cancel.cancel();
    assert!(
        !wait_or_cancel(
            &session,
            Duration::from_secs(1),
            tokio::time::Instant::now()
        )
        .await
    );
    assert_eq!(
        session.client.set_typing_sharing(true),
        Err(LiveError::Disabled)
    );
}

impl Harness {
    fn inbound(&mut self, json: &str) -> InboundOutcome {
        self.call(|reply| Cmd::InboundFrame {
            json: json.to_owned(),
            reply,
        })
    }
}

/// A second device on the same vault that drives valid challenge, ack, and typing traffic.
/// Its clock stays on the receiver's timeline: the wall is the latest challenge the peer saw and
/// the monotonic reading is constant, so the core never advances the peer's wall past the
/// receiver's clock (a millisecond of monotonic rounding otherwise makes frames look future).
struct PeerSender {
    client: Client,
    device: DeviceId,
    generation: LiveEnableGeneration,
    wall: std::cell::Cell<i64>,
    _directory: tempfile::TempDir,
}

fn peer_clock(peer: &PeerSender) -> LiveClock {
    LiveClock {
        wall_ms: peer.wall.get(),
        mono_ms: 0,
    }
}

fn peer_sender(
    fixture: &crate::tests::Fixture,
    gateway: DeviceId,
    conversations: &[ConversationId],
) -> PeerSender {
    use peppy_client_core::{ClientConfig, DatabaseKey, VaultId};
    let directory = tempfile::tempdir().unwrap();
    let device = DeviceId::new();
    let vault: uuid::Uuid = fixture.binding.vault_id.parse().unwrap();
    let client = Client::open(
        ClientConfig {
            database_path: directory.path().join("peer.db"),
            vault_id: VaultId(vault),
            device_id: device,
        },
        DatabaseKey::new(&[9; 32]).unwrap(),
    )
    .unwrap();
    client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let now = wall_ms();
    let projections: Vec<_> = conversations
        .iter()
        .map(|conversation_id| RcsEligibilityProjection {
            conversation_id: *conversation_id,
            eligibility: RcsEligibility::Eligible,
            feature_bits: 1,
            mapping_revision: 1,
            observed_at_ms: now,
            gateway_device_id: device,
        })
        .collect();
    client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: device,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &projections,
            now,
        )
        .unwrap();
    let peer = PeerSender {
        generation: LiveEnableGeneration(0),
        wall: std::cell::Cell::new(now),
        client,
        device,
        _directory: directory,
    };
    let generation = peer
        .client
        .enable_live_typing(
            LiveEnableContext {
                trusted_roster: vec![device, gateway],
                local_gateway_device_id: device,
                local_executor: LiveExecutor::CurrentGateway,
            },
            peer_clock(&peer),
        )
        .unwrap();
    PeerSender { generation, ..peer }
}

/// Ingests the peer's capability journal into the receiver so it can judge the peer's typing.
fn share_capabilities(peer: &PeerSender, receiver: &Client) {
    let pending = peer.client.pending_outbox().unwrap();
    for envelope in &pending {
        peer.client.ack_outbox(envelope.envelope_id).unwrap();
    }
    for (index, envelope) in pending.iter().enumerate() {
        let cursor = peppy_client_core::Cursor(index as u64 + 1);
        let result = receiver.ingest(envelope, cursor).unwrap();
        assert!(matches!(
            result,
            peppy_client_core::IngestResult::Journaled | peppy_client_core::IngestResult::Duplicate
        ));
    }
    receiver.apply_pending(100).unwrap();
}

fn seal_started(peer: &PeerSender, conversation: ConversationId) -> String {
    let outbound = peer
        .client
        .seal_typing_signal_v2(
            conversation,
            peer.device,
            TypingOriginV2::GoogleContact,
            None,
            TypingStateV2::Started,
            peer_clock(peer),
        )
        .unwrap()
        .unwrap();
    serde_json::to_string(&outbound.signal).unwrap()
}

fn peer_answer(peer: &PeerSender, challenge: &str) -> String {
    // The receiver's effective wall clock can run ahead of real time by a millisecond. The peer
    // must not judge the challenge to be from the future, so its clock is at least the challenge's.
    let header: serde_json::Value = serde_json::from_str(challenge).unwrap();
    let challenge_sent: i64 = header["sent_at_ms"].as_str().unwrap().parse().unwrap();
    peer.wall.set(peer.wall.get().max(challenge_sent));
    process_inbound_frame(
        &peer.client,
        &mut InboundTyping::default(),
        challenge,
        Some(peer.generation),
        peer_clock(peer),
    )
    .unwrap()
    .expect("peer answers the challenge")
}

#[tokio::test(flavor = "current_thread")]
async fn refused_first_follow_up_stops_remaining_frames() {
    let (_fixture, session, _) = real_supervisor_session("http://127.0.0.1:9");
    let (commands, mut received) = mpsc::unbounded_channel();
    session.live_typing.install(commands);
    let (left, right) = tokio::io::duplex(4096);
    let mut socket =
        WebSocketStream::from_raw_socket(left, tungstenite::protocol::Role::Client, None).await;
    let mut peer =
        WebSocketStream::from_raw_socket(right, tungstenite::protocol::Role::Server, None).await;
    let outcome = InboundOutcome {
        wire: Some("reply".into()),
        follow_ups: vec!["first".into(), "second".into()],
        mark: Some(SealMark {
            seq: 1,
            sharing_epoch: 0,
            state: TypingStateV2::Stopped,
        }),
        suspended: false,
    };
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let observed = attempts.clone();
    let actor = tokio::spawn(async move {
        while let Some(Cmd::ConfirmTransmit { mark, reply }) = received.recv().await {
            observed.lock().unwrap().push(mark.state);
            let _ = reply.send(Admission::Rejected);
        }
    });
    let end = send_inbound_outcome(&session, &mut socket, outcome).await;
    assert!(end.is_none());
    assert_eq!(*attempts.lock().unwrap(), [TypingStateV2::Started]);
    actor.abort();
    let message = futures_util::poll!(peer.next());
    assert!(
        matches!(message, std::task::Poll::Ready(Some(Ok(Message::Text(text)))) if text == "reply")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn sharing_off_still_sends_control_reply_without_vault_follow_up() {
    let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let local = fixture.binding.device_id.parse().unwrap();
    let peer = peer_sender(&fixture, local, &[conversation]);
    share_capabilities(&peer, &session.client);
    install_gateway(&session, &peer.device.to_string());
    session.set_status(|status| status.rcs_live_roster.push(peer.device.to_string()));
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let start = h.sealed.try_recv().unwrap().json;
    let sent_at: i64 = serde_json::from_str::<serde_json::Value>(&start).unwrap()["sent_at_ms"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    peer.wall.set(peer.wall.get().max(sent_at));
    let challenge = peer
        .client
        .open_typing_signal_v2_json(&start, peer_clock(&peer))
        .unwrap()
        .reply
        .unwrap();
    assert!(h.sharing(false).is_ok());
    let outcome = h.inbound(&serde_json::to_string(&challenge).unwrap());
    assert!(outcome.wire.is_some());
    assert!(outcome.follow_ups.is_empty());
    let (left, right) = tokio::io::duplex(4096);
    let mut socket =
        WebSocketStream::from_raw_socket(left, tungstenite::protocol::Role::Client, None).await;
    let mut remote =
        WebSocketStream::from_raw_socket(right, tungstenite::protocol::Role::Server, None).await;
    assert!(send_inbound_outcome(&session, &mut socket, outcome)
        .await
        .is_none());
    assert!(matches!(
        futures_util::poll!(remote.next()),
        std::task::Poll::Ready(Some(Ok(Message::Text(_))))
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn socket_sends_ack_then_active_start_after_challenge() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (fixture, session, conversation) = real_supervisor_session(&origin);
    let local: DeviceId = fixture.binding.device_id.parse().unwrap();
    let peer = peer_sender(&fixture, local, &[conversation]);
    share_capabilities(&peer, &session.client);
    install_gateway(&session, &peer.device.to_string());
    session.set_status(|status| status.rcs_live_roster.push(peer.device.to_string()));
    start(session.clone());
    let mut socket = accept_live_peer(&listener).await;
    send_server_hello(&mut socket).await;
    wait_for_live_enabled(&session, true).await;

    assert!(request_send_typing(&session, conversation, TypingStateV2::Started).await);
    let Some(Ok(Message::Text(start))) = timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
    else {
        panic!("missing start");
    };
    let sent_at: i64 = serde_json::from_str::<serde_json::Value>(&start).unwrap()["sent_at_ms"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    peer.wall.set(peer.wall.get().max(sent_at));
    let challenge = peer
        .client
        .open_typing_signal_v2_json(&start, peer_clock(&peer))
        .unwrap()
        .reply
        .expect("peer challenges the start");
    socket
        .send(Message::Text(
            serde_json::to_string(&challenge).unwrap().into(),
        ))
        .await
        .unwrap();
    let Some(Ok(Message::Text(ack))) = timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
    else {
        panic!("missing ack");
    };
    let Some(Ok(Message::Text(replay))) = timeout(Duration::from_secs(2), socket.next())
        .await
        .expect("missing replay")
    else {
        panic!("missing replay");
    };
    let ack_sent: i64 = serde_json::from_str::<serde_json::Value>(&ack).unwrap()["sent_at_ms"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    peer.wall.set(peer.wall.get().max(ack_sent));
    peer.client
        .open_typing_signal_v2_json(&ack, peer_clock(&peer))
        .unwrap();
    let replay_sent: i64 = serde_json::from_str::<serde_json::Value>(&replay).unwrap()
        ["sent_at_ms"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    peer.wall.set(peer.wall.get().max(replay_sent));
    let result = peer
        .client
        .open_typing_signal_v2_json(&replay, peer_clock(&peer))
        .unwrap();
    assert!(matches!(
        result.action,
        Some(LiveAction::GatewayTypingIntent { .. })
    ));
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

/// Drives challenge then ack through the actor, leaving the peer validated on the receiver.
fn complete_handshake(h: &mut Harness, peer: &PeerSender, conversation: ConversationId) {
    let challenge = h
        .inbound(&seal_started(peer, conversation))
        .wire
        .expect("challenge for an unknown session");
    let ack = peer_answer(peer, &challenge);
    assert!(h.inbound(&ack).wire.is_none());
}

#[test]
fn reply_counter_reports_produced_even_before_transport_sends() {
    let (fixture, session, _) = real_supervisor_session("http://127.0.0.1:9");
    let conversation = ConversationId::new();
    let local = fixture.binding.device_id.parse().unwrap();
    let peer = peer_sender(&fixture, local, &[conversation]);
    share_capabilities(&peer, &session.client);
    let mut h = harness(&session);
    h.send(Cmd::GatewayRefresh(status_refresh(
        &session,
        &[&fixture.binding.device_id, &peer.device.to_string()],
        true,
    )));
    h.send(Cmd::SocketUp);
    assert!(h.inbound(&seal_started(&peer, conversation)).wire.is_some());
    assert!(h.actor.counts.summary().contains("replies_produced=1"));
}

/// A produced reply that reaches the final boundary cancelled is withheld with its follow-ups
/// and classified as `reply_refused`. Cancellation cannot be injected between the two reads in
/// `publish_inbound` without a production seam, so this covers the cancelled-at-boundary branch.
#[test]
fn cancelled_final_boundary_withholds_the_reply_and_records_reply_refused() {
    let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let local = fixture.binding.device_id.parse().unwrap();
    let peer = peer_sender(&fixture, local, &[conversation]);
    share_capabilities(&peer, &session.client);
    let mut h = harness(&session);
    h.send(Cmd::GatewayRefresh(status_refresh(
        &session,
        &[&fixture.binding.device_id, &peer.device.to_string()],
        true,
    )));
    h.send(Cmd::SocketUp);
    let clock = session.live_typing.clock();
    let outcome = session
        .client
        .open_typing_signal_v2_json(&seal_started(&peer, conversation), clock)
        .unwrap();
    assert!(outcome.reply.is_some(), "the start is challenged");
    session.cancel.cancel();
    let capture = diagnostics::start_capture();
    let inbound = h.actor.publish_inbound(outcome, clock);
    let records = diagnostics::finish_capture(capture);
    assert!(inbound.wire.is_none());
    assert!(inbound.follow_ups.is_empty());
    assert!(inbound.mark.is_none());
    assert!(recorded(
        &records,
        EVENT_TYPING_INBOUND,
        &[(FIELD_OUTCOME, typing_inbound_outcome::REPLY_REFUSED)],
    ));
    assert!(!recorded(
        &records,
        EVENT_TYPING_INBOUND,
        &[(FIELD_OUTCOME, typing_inbound_outcome::REPLY_SENT)],
    ));
}

/// A receiver with a linked gateway and a peer device that can start and answer typing.
fn peer_ready_session(
    origin: &str,
) -> (
    crate::tests::Fixture,
    Arc<Session>,
    ConversationId,
    PeerSender,
) {
    let (fixture, session, conversation) = real_supervisor_session(origin);
    let local: DeviceId = fixture.binding.device_id.parse().unwrap();
    let peer = peer_sender(&fixture, local, &[conversation]);
    share_capabilities(&peer, &session.client);
    install_gateway(&session, &peer.device.to_string());
    session.set_status(|status| status.rcs_live_roster.push(peer.device.to_string()));
    (fixture, session, conversation, peer)
}

/// The peer's challenge to a start the receiver sealed.
fn peer_challenge(peer: &PeerSender, start: &str) -> String {
    let sent_at: i64 = serde_json::from_str::<serde_json::Value>(start).unwrap()["sent_at_ms"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    peer.wall.set(peer.wall.get().max(sent_at));
    let challenge = peer
        .client
        .open_typing_signal_v2_json(start, peer_clock(peer))
        .unwrap()
        .reply
        .expect("peer challenges the start");
    serde_json::to_string(&challenge).unwrap()
}

/// The peer's answer to a challenge: its acknowledgement and the replayed starts that follow it.
fn peer_answer_with_replays(peer: &PeerSender, challenge: &str) -> (String, Vec<String>) {
    let header: serde_json::Value = serde_json::from_str(challenge).unwrap();
    let challenge_sent: i64 = header["sent_at_ms"].as_str().unwrap().parse().unwrap();
    peer.wall.set(peer.wall.get().max(challenge_sent));
    let outcome = peer
        .client
        .open_typing_signal_v2_json(challenge, peer_clock(peer))
        .unwrap();
    let ack = serde_json::to_string(&outcome.reply.expect("peer answers the challenge")).unwrap();
    let replays = outcome
        .follow_ups
        .iter()
        .map(|frame| serde_json::to_string(frame).unwrap())
        .collect();
    (ack, replays)
}

/// Whether `records` holds `event` with exactly these fields, in this order.
fn recorded(records: &diagnostics::Captured, event: u32, fields: &[(u32, i64)]) -> bool {
    records
        .iter()
        .any(|(seen, seen_fields)| *seen == event && seen_fields == fields)
}

/// Sums the event 29 deltas per cause code.
fn core_deltas(records: &diagnostics::Captured) -> HashMap<i64, u64> {
    let mut deltas = HashMap::new();
    for (_, fields) in records
        .iter()
        .filter(|(event, _)| *event == EVENT_LIVE_TYPING)
    {
        let field = |code: u32| {
            fields
                .iter()
                .find(|(seen, _)| *seen == code)
                .map(|(_, value)| *value)
                .expect("event 29 carries the field")
        };
        let delta = u64::try_from(field(FIELD_COUNT)).expect("deltas are positive");
        *deltas.entry(field(FIELD_REASON)).or_insert(0) += delta;
    }
    deltas
}

/// Cumulative core cause counters by code, zero counts included.
fn core_counters(session: &Session) -> HashMap<i64, u64> {
    session
        .client
        .live_typing_counters()
        .unwrap()
        .into_iter()
        .map(|(cause, count)| (i64::from(cause as u16), count))
        .collect()
}

#[test]
fn diagnostics_off_makes_no_core_counter_read() {
    let (_fixture, session, conversation, peer) = peer_ready_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let _ = h.sealed.try_recv();
    assert!(h.inbound(&seal_started(&peer, conversation)).wire.is_some());
    assert!(!diagnostics::enabled());
    assert_eq!(h.actor.counter_reads, 0);
}

#[test]
fn first_read_after_diagnostics_turns_on_sets_the_baseline() {
    let (_fixture, session, conversation, _peer) = peer_ready_session("http://127.0.0.1:9");
    let mut h = harness(&session);
    h.send(Cmd::SocketUp);
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let _ = h.sealed.try_recv();
    let capture = diagnostics::start_capture();
    // The first read (the stop) sets the baseline at seal_stopped = 1 and records nothing. The
    // second stop has no active start to end, so the core refuses it: seal_budget moves by one.
    assert!(h.send_typing(conversation, TypingStateV2::Stopped));
    let _ = h.sealed.try_recv();
    assert!(!h.send_typing(conversation, TypingStateV2::Stopped));
    let records = diagnostics::finish_capture(capture);
    assert_eq!(h.actor.counter_reads, 2);
    assert_eq!(core_deltas(&records), HashMap::from([(6, 1)]));
    assert!(recorded(
        &records,
        EVENT_LIVE_TYPING,
        &[(FIELD_REASON, 6), (FIELD_COUNT, 1)],
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn cold_start_exchange_records_socket_send_and_inbound_events_with_core_deltas() {
    let (_fixture, session, conversation, peer) = peer_ready_session("http://127.0.0.1:9");
    let (commands, mut received) = mpsc::unbounded_channel();
    session.live_typing.install(commands);
    let responder = tokio::spawn(async move {
        while let Some(Cmd::ConfirmTransmit { reply, .. }) = received.recv().await {
            let _ = reply.send(Admission::Transmit);
        }
    });
    let (left, right) = tokio::io::duplex(4096);
    let mut socket =
        WebSocketStream::from_raw_socket(left, tungstenite::protocol::Role::Client, None).await;
    let mut remote =
        WebSocketStream::from_raw_socket(right, tungstenite::protocol::Role::Server, None).await;
    let mut h = harness(&session);

    let capture = diagnostics::start_capture();
    h.send(Cmd::SocketUp);
    let before = core_counters(&session);
    // The receiver starts typing, the peer challenges it, and the receiver answers.
    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let start = h.sealed.try_recv().expect("the start is sealed").json;
    let challenge = peer_challenge(&peer, &start);
    let outcome = h.inbound(&challenge);
    assert!(outcome.wire.is_some(), "receiver answers the challenge");
    let follow_ups = outcome.follow_ups.len() as i64;
    assert!(send_inbound_outcome(&session, &mut socket, outcome)
        .await
        .is_none());
    assert!(matches!(
        futures_util::poll!(remote.next()),
        std::task::Poll::Ready(Some(Ok(Message::Text(_))))
    ));
    // The peer's own start is challenged, answered, and its replayed start then displays.
    let challenge = h
        .inbound(&seal_started(&peer, conversation))
        .wire
        .expect("receiver challenges the peer's start");
    let (ack, replays) = peer_answer_with_replays(&peer, &challenge);
    assert!(h.inbound(&ack).wire.is_none());
    assert_eq!(replays.len(), 1, "the answer replays one active start");
    for replay in &replays {
        assert!(h.inbound(replay).wire.is_none());
    }
    let records = diagnostics::finish_capture(capture);
    responder.abort();

    let after = core_counters(&session);
    let expected: HashMap<i64, u64> = after
        .iter()
        .filter_map(|(code, end)| {
            let start = before[code];
            (*end > start).then_some((*code, end - start))
        })
        .collect();
    assert_eq!(core_deltas(&records), expected);
    for code in [21, 26, 28, 30, 32] {
        assert!(expected.contains_key(&code), "cause {code} moved");
    }
    assert!(recorded(
        &records,
        EVENT_LIVE_SOCKET,
        &[(FIELD_REASON, live_socket_reason::TYPING_ENABLED)],
    ));
    assert!(recorded(
        &records,
        EVENT_TYPING_SEND,
        &[(FIELD_OUTCOME, typing_send_outcome::SEALED)],
    ));
    assert!(recorded(
        &records,
        EVENT_TYPING_INBOUND,
        &[(FIELD_OUTCOME, typing_inbound_outcome::REPLY_SENT)],
    ));
    assert!(recorded(
        &records,
        EVENT_TYPING_INBOUND,
        &[
            (FIELD_OUTCOME, typing_inbound_outcome::FOLLOW_UPS_SENT),
            (FIELD_COUNT, follow_ups),
        ],
    ));
    assert!(recorded(
        &records,
        EVENT_TYPING_INBOUND,
        &[(FIELD_OUTCOME, typing_inbound_outcome::DISPLAY_STARTED)],
    ));
}

fn session_id_of(frame: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(frame).unwrap();
    value["session_id"].as_str().unwrap().to_owned()
}

#[test]
fn inbound_publication_follows_the_incarnation_that_admitted_it() {
    let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    // Frozen suspend clock: the harness must not depend on real elapsed time under test load.
    session
        .live_typing
        .install_suspend_clock(Arc::new(TestSuspendClock::new()));
    let gateway = fixture.binding.device_id.parse().unwrap();
    let (conv_a, conv_b, conv_c) = (
        ConversationId::new(),
        ConversationId::new(),
        ConversationId::new(),
    );
    let peer = peer_sender(&fixture, gateway, &[conv_a, conv_b, conv_c]);
    share_capabilities(&peer, &session.client);
    let peer_id = peer.device.to_string();
    let mut h = harness(&session);
    h.send(Cmd::GatewayRefresh(status_refresh(
        &session,
        &[&fixture.binding.device_id, &peer_id],
        true,
    )));
    h.send(Cmd::SocketUp);
    let first = h.actor.state.generation().unwrap();
    complete_handshake(&mut h, &peer, conv_a);

    let frame_b = seal_started(&peer, conv_b);
    assert!(h.inbound(&frame_b).wire.is_none());
    assert_eq!(h.actor.inbound.displays[&(conv_b, None)].generation, first);
    assert!(!h.actor.inbound.displays.contains_key(&(conversation, None)));

    let extra = DeviceId::new().to_string();
    h.send(Cmd::GatewayRefresh(status_refresh(
        &session,
        &[&fixture.binding.device_id, &peer_id, &extra],
        true,
    )));
    let second = h.actor.state.generation().unwrap();
    assert_ne!(first, second);
    assert!(h.actor.inbound.displays.is_empty());

    let challenge = h
        .inbound(&frame_b)
        .wire
        .expect("the replayed frame is a new demand under the new incarnation");
    assert!(h.actor.inbound.displays.is_empty());
    let ack = peer_answer(&peer, &challenge);
    assert!(h.inbound(&ack).wire.is_none());
    assert!(h.inbound(&seal_started(&peer, conv_c)).wire.is_none());
    assert_eq!(h.actor.inbound.displays[&(conv_c, None)].generation, second);
}

#[test]
fn revoke_then_restore_refreshes_pending_together_are_applied_in_order() {
    let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    session
        .live_typing
        .install_suspend_clock(Arc::new(TestSuspendClock::new()));
    let gateway = fixture.binding.device_id.clone();
    let (conv_a, conv_b) = (ConversationId::new(), ConversationId::new());
    let peer = peer_sender(&fixture, gateway.parse().unwrap(), &[conv_a, conv_b]);
    share_capabilities(&peer, &session.client);
    let peer_id = peer.device.to_string();
    let mut h = harness(&session);
    h.send(Cmd::GatewayRefresh(status_refresh(
        &session,
        &[&gateway, &peer_id],
        true,
    )));
    h.send(Cmd::SocketUp);
    let first = h.actor.state.generation().unwrap();
    complete_handshake(&mut h, &peer, conv_a);
    assert!(h.inbound(&seal_started(&peer, conv_b)).wire.is_none());
    assert!(h.actor.inbound.displays.contains_key(&(conv_b, None)));
    assert!(!h.actor.inbound.peers.is_empty());

    assert!(h.send_typing(conversation, TypingStateV2::Started));
    let mark = h.next_mark();

    // The harness applies each message in arrival order, so this checks the payload ordering only.
    // Coalescing of two refreshes queued while the actor is busy is covered by
    // `coalesced_refreshes_revoke_then_restore_retire_the_pending_incarnation`.
    h.send(Cmd::GatewayRefresh(status_refresh(&session, &[], false)));
    h.send(Cmd::GatewayRefresh(status_refresh(
        &session,
        &[&gateway, &peer_id],
        true,
    )));

    assert_eq!(h.confirm(mark), Admission::Rejected);
    assert!(h.actor.inbound.displays.is_empty());
    assert!(h.actor.inbound.peers.is_empty());
    assert_ne!(Some(first), h.actor.state.generation());
    assert!(h.actor.state.generation().is_some());
}

/// Status copies happen under a brief lock. A Store-waiting actor must leave the status path and
/// Tokio cancellation live; the Store is released by an independent OS thread with a bound.
#[tokio::test(flavor = "current_thread")]
async fn actor_waiting_on_store_holds_no_status_lock_for_refresh_or_cancellation() {
    let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let (probe_tx, probe_rx) = std::sync::mpsc::channel();
    session.live_typing.install_status_probe(probe_tx);
    start(session.clone());
    let store_client = session.client.clone();
    let (held, reached) = std::sync::mpsc::channel();
    let (release, unblock) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let store_lock = store_client.hold_store_lock_for_test().unwrap();
        held.send(()).unwrap();
        let _ = unblock.recv_timeout(Duration::from_secs(5));
        drop(store_lock);
    });
    reached.recv().unwrap();

    let sending_session = session.clone();
    let sending = tokio::spawn(async move {
        request_send_typing(&sending_session, conversation, TypingStateV2::Started).await
    });
    timeout(Duration::from_secs(2), async {
        loop {
            if probe_rx.try_recv().is_ok() {
                return;
            }
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the actor never reached the Store after reading status");

    let started = Instant::now();
    roster_refresh(&session, &fixture.binding.device_id, false);
    session.set_status(|status| status.rcs_live_roster.clear());
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "status path blocked behind a Store-waiting actor"
    );
    session.cancel.cancel();
    let sent = timeout(Duration::from_secs(2), sending)
        .await
        .expect("cancellation was blocked behind the Store")
        .unwrap();
    assert!(!sent);
    let _ = release.send(());
    holder.join().unwrap();
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

#[tokio::test]
async fn internal_clock_retirement_reconnects_for_a_fresh_incarnation() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (fixture, session, first_conversation) = real_supervisor_session(&origin);
    let second_conversation = ConversationId::new();
    let gateway: DeviceId = fixture.binding.device_id.parse().unwrap();
    let now = wall_ms();
    // A capability publish replaces the gateway's eligibility set, so both conversations go in one.
    session
        .client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: gateway,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 3,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &[first_conversation, second_conversation].map(|conversation_id| {
                RcsEligibilityProjection {
                    conversation_id,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 3,
                    observed_at_ms: now,
                    gateway_device_id: gateway,
                }
            }),
            now,
        )
        .unwrap();
    start(session.clone());

    let mut first_peer = accept_live_peer(&listener).await;
    send_server_hello(&mut first_peer).await;
    wait_for_live_enabled(&session, true).await;
    assert!(request_send_typing(&session, first_conversation, TypingStateV2::Started).await);
    let Ok(Some(Ok(Message::Text(frame)))) =
        timeout(Duration::from_secs(5), first_peer.next()).await
    else {
        panic!("the first incarnation did not transmit");
    };
    let first_session = session_id_of(&frame);

    // Force the supported core Clock outcome: a monotonic reading behind the core's last one.
    session.live_typing.override_mono(Some(0));
    assert!(!request_send_typing(&session, second_conversation, TypingStateV2::Started).await);
    session.live_typing.override_mono(None);

    let mut second_peer = timeout(Duration::from_secs(7), accept_live_peer(&listener))
        .await
        .expect("the supervisor did not reconnect after an internal retirement");
    send_server_hello(&mut second_peer).await;
    wait_for_live_enabled(&session, true).await;
    assert!(request_send_typing(&session, second_conversation, TypingStateV2::Started).await);
    let Ok(Some(Ok(Message::Text(frame)))) =
        timeout(Duration::from_secs(5), second_peer.next()).await
    else {
        panic!("the fresh incarnation did not transmit");
    };
    assert_ne!(first_session, session_id_of(&frame));
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

/// Publishes eligibility for every given conversation at once; a publish replaces the set.
fn publish_gateway_conversations(
    fixture: &crate::tests::Fixture,
    session: &Session,
    conversations: &[ConversationId],
) {
    let gateway: DeviceId = fixture.binding.device_id.parse().unwrap();
    let now = wall_ms();
    let projections: Vec<_> = conversations
        .iter()
        .map(|conversation_id| RcsEligibilityProjection {
            conversation_id: *conversation_id,
            eligibility: RcsEligibility::Eligible,
            feature_bits: 1,
            mapping_revision: 100,
            observed_at_ms: now,
            gateway_device_id: gateway,
        })
        .collect();
    session
        .client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id: gateway,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 100,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &projections,
            now,
        )
        .unwrap();
}

async fn wait_until(what: &str, ready: impl Fn() -> bool) {
    timeout(Duration::from_secs(5), async {
        while !ready() {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

async fn display_count(session: &Session) -> usize {
    ask(session, |reply| Cmd::DisplayCount { reply })
        .await
        .unwrap_or(0)
}

async fn wait_for_expire_requests(session: &Session, expected: usize) {
    timeout(Duration::from_secs(5), async {
        loop {
            let progress = session.live_typing.expire_progress.notified();
            if session.live_typing.expire_requests.load(Ordering::Acquire) >= expected {
                return;
            }
            progress.await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {expected} queued Expire requests"));
}

async fn advance_supervisor_turns(session: &Session, additional_turns: usize) {
    let target = session.live_typing.supervisor_turns.load(Ordering::Acquire) + additional_turns;
    while session.live_typing.supervisor_turns.load(Ordering::Acquire) < target {
        let progress = session.live_typing.supervisor_progress.notified();
        session.live_context_wake.notify_one();
        if session.live_typing.supervisor_turns.load(Ordering::Acquire) < target {
            timeout(Duration::from_secs(5), progress)
                .await
                .expect("timed out waiting for a supervisor turn");
        }
    }
}

fn hold_store(session: &Session) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let store_client = session.client.clone();
    let (held, reached) = std::sync::mpsc::channel();
    let (release, unblock) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let store_lock = store_client.hold_store_lock_for_test().unwrap();
        held.send(()).unwrap();
        let _ = unblock.recv_timeout(Duration::from_secs(10));
        drop(store_lock);
    });
    reached.recv().unwrap();
    (release, holder)
}

/// DAR2-01: all user slots occupied while the Store is held. Control asks keep the supervisor
/// alive; after release the same session transmits, and cancellation was live throughout.
#[tokio::test(flavor = "current_thread")]
async fn user_request_saturation_does_not_stop_the_supervisor() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (fixture, session, conversation) = real_supervisor_session(&origin);
    let second = ConversationId::new();
    publish_gateway_conversations(&fixture, &session, &[conversation, second]);
    start(session.clone());
    let mut peer = accept_live_peer(&listener).await;
    send_server_hello(&mut peer).await;
    wait_for_live_enabled(&session, true).await;

    let (release, holder) = hold_store(&session);
    let mut senders = Vec::new();
    for _ in 0..REQUEST_LIMIT {
        let sending = session.clone();
        senders.push(tokio::spawn(async move {
            request_send_typing(&sending, conversation, TypingStateV2::Started).await
        }));
    }
    wait_until("the user budget to saturate", || {
        session.live_typing.in_flight.load(Ordering::Acquire) == REQUEST_LIMIT
    })
    .await;
    // Overload is a refusal, not a cancellation: the call returns at once with `false`.
    assert!(!request_send_typing(&session, second, TypingStateV2::Started).await);
    assert!(!session.cancel.is_cancelled());

    // Inbound traffic and supervisor ticks arrive while saturated.
    peer.send(Message::Text("{}".into())).await.unwrap();
    sleep(Duration::from_millis(60)).await;

    release.send(()).unwrap();
    holder.join().unwrap();
    for sending in senders {
        timeout(Duration::from_secs(5), sending)
            .await
            .expect("a saturated request never completed")
            .unwrap();
    }
    assert!(request_send_typing(&session, second, TypingStateV2::Started).await);
    let transmitted = timeout(Duration::from_secs(5), async {
        loop {
            if let Some(Ok(Message::Text(_))) = peer.next().await {
                return;
            }
        }
    })
    .await;
    assert!(
        transmitted.is_ok(),
        "the supervisor stopped transmitting after saturation"
    );
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

/// Cancellation stays live while every user slot is occupied and the Store is held.
#[tokio::test(flavor = "current_thread")]
async fn cancellation_completes_saturated_requests_while_the_store_is_held() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (_fixture, session, conversation) = real_supervisor_session(&origin);
    start(session.clone());
    let mut peer = accept_live_peer(&listener).await;
    send_server_hello(&mut peer).await;
    wait_for_live_enabled(&session, true).await;

    let (release, holder) = hold_store(&session);
    let mut senders = Vec::new();
    for _ in 0..REQUEST_LIMIT {
        let sending = session.clone();
        senders.push(tokio::spawn(async move {
            request_send_typing(&sending, conversation, TypingStateV2::Started).await
        }));
    }
    wait_until("the user budget to saturate", || {
        session.live_typing.in_flight.load(Ordering::Acquire) == REQUEST_LIMIT
    })
    .await;

    session.cancel.cancel();
    for sending in senders {
        timeout(Duration::from_secs(2), sending)
            .await
            .expect("cancellation was blocked behind the saturated Store")
            .unwrap();
    }
    release.send(()).unwrap();
    holder.join().unwrap();
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

/// DAR2-02: the actor is blocked on the Store with an expired display deadline. Many supervisor
/// turns queue exactly one Expire; after release the flag clears and cancellation still drains.
#[tokio::test(flavor = "current_thread")]
async fn expiry_requests_coalesce_while_the_actor_is_blocked() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (fixture, session, conversation) = real_supervisor_session(&origin);
    // Pin before admission so slow setup cannot put the display deadline beyond 60_000.
    session.live_typing.override_mono(Some(0));
    session.live_typing.set_suspend_ticks_enabled(false);
    let (conv_a, conv_b) = (ConversationId::new(), ConversationId::new());
    let gateway: DeviceId = fixture.binding.device_id.parse().unwrap();
    let peer = peer_sender(&fixture, gateway, &[conv_a, conv_b]);
    share_capabilities(&peer, &session.client);
    session.set_status(|status| status.rcs_live_roster.push(peer.device.to_string()));
    start(session.clone());
    let mut server = accept_live_peer(&listener).await;
    send_server_hello(&mut server).await;
    wait_for_live_enabled(&session, true).await;

    // Challenge, ack, and a display, all over the real socket.
    server
        .send(Message::Text(seal_started(&peer, conv_a).into()))
        .await
        .unwrap();
    let Ok(Some(Ok(Message::Text(challenge)))) =
        timeout(Duration::from_secs(5), server.next()).await
    else {
        panic!("the receiver did not challenge the peer");
    };
    server
        .send(Message::Text(peer_answer(&peer, &challenge).into()))
        .await
        .unwrap();
    server
        .send(Message::Text(seal_started(&peer, conv_b).into()))
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        while display_count(&session).await == 0 {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the display was not published");

    let (probe_tx, probe_rx) = std::sync::mpsc::channel();
    session.live_typing.install_status_probe(probe_tx);
    let (release, holder) = hold_store(&session);
    // Enqueue the blocking request and make the deadline due without yielding, so the supervisor
    // cannot park on a tick between the two: the expiry is due while the actor is busy.
    let (reply, blocked) = oneshot::channel();
    session
        .live_typing
        .sender()
        .unwrap()
        .send(Cmd::SendTyping {
            conversation_id: conversation,
            state: TypingStateV2::Started,
            reply,
        })
        .unwrap();
    session.live_typing.override_mono(Some(60_000));
    timeout(Duration::from_secs(5), async {
        loop {
            if probe_rx.try_recv().is_ok() {
                return;
            }
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the actor never reached the Store");

    // Wake the supervisor so it recomputes the now-overdue deadline, then observe the enqueue
    // before driving more turns. This establishes both sides of the exactly-one assertion.
    session.live_context_wake.notify_one();
    wait_for_expire_requests(&session, 1).await;
    advance_supervisor_turns(&session, 8).await;
    assert_eq!(
        session.live_typing.expire_requests.load(Ordering::Acquire),
        1,
        "supervisor turns must queue exactly one Expire"
    );
    assert_eq!(
        session
            .live_typing
            .expiry_offers_while_pending
            .load(Ordering::Acquire),
        0,
        "a pending expiry must not be offered again"
    );

    release.send(()).unwrap();
    holder.join().unwrap();
    timeout(Duration::from_secs(5), blocked)
        .await
        .expect("the blocked request never completed")
        .unwrap();
    wait_until("the queued expiry to be handled", || {
        !session.live_typing.expire_pending()
    })
    .await;
    session.live_typing.override_mono(None);
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

/// Two refreshes arrive while the actor is still inside a Store-blocked typing request, so both
/// are pending when the actor next runs: one wake is queued and the second refresh coalesces into
/// the first. The superseded refresh must start a fresh incarnation, so a frame sealed before the
/// revocation is rejected at the final boundary and never reaches the socket.
#[tokio::test(flavor = "current_thread")]
async fn coalesced_refreshes_revoke_then_restore_retire_the_pending_incarnation() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (fixture, session, conversation) = real_supervisor_session(&origin);
    let second = ConversationId::new();
    publish_gateway_conversations(&fixture, &session, &[conversation, second]);
    start(session.clone());
    let mut peer = accept_live_peer(&listener).await;
    send_server_hello(&mut peer).await;
    wait_for_live_enabled(&session, true).await;
    let gateway = fixture.binding.device_id.clone();

    let (probe_tx, probe_rx) = std::sync::mpsc::channel();
    session.live_typing.install_status_probe(probe_tx);
    let (release, holder) = hold_store(&session);
    let pre_revocation = tokio::spawn({
        let sending = session.clone();
        async move { request_send_typing(&sending, conversation, TypingStateV2::Started).await }
    });
    timeout(Duration::from_secs(5), async {
        loop {
            if probe_rx.try_recv().is_ok() {
                return;
            }
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the actor never reached the Store");

    // Revoke, then restore the same roster; both arrive before the actor handles either.
    session
        .live_typing
        .submit_gateway_refresh(&session, status_refresh(&session, &[], false));
    session.live_typing.submit_gateway_refresh(
        &session,
        status_refresh(&session, &[gateway.as_str()], true),
    );
    assert_eq!(
        session.live_typing.refresh_wakes.load(Ordering::Acquire),
        1,
        "the refresh inbox must queue exactly one wake"
    );

    release.send(()).unwrap();
    holder.join().unwrap();
    timeout(Duration::from_secs(5), pre_revocation)
        .await
        .expect("the blocked request never completed")
        .unwrap();

    match timeout(Duration::from_millis(500), peer.next()).await {
        Err(_) => {}
        Ok(Some(Ok(Message::Text(_)))) => {
            panic!("a frame sealed before the coalesced revocation reached the socket")
        }
        Ok(_) => {}
    }
    assert!(request_send_typing(&session, second, TypingStateV2::Started).await);
    let transmitted = timeout(Duration::from_secs(5), async {
        loop {
            if let Some(Ok(Message::Text(_))) = peer.next().await {
                return;
            }
        }
    })
    .await;
    assert!(
        transmitted.is_ok(),
        "the fresh incarnation did not transmit"
    );
    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
}

/// The actor on its own thread with no supervisor, so each test controls every wake.
struct BareActor {
    commands: mpsc::UnboundedSender<Cmd>,
    thread: Option<thread::JoinHandle<()>>,
    sealed: mpsc::Receiver<SealedFrame>,
}

fn spawn_bare_actor(session: &Arc<Session>) -> BareActor {
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (sealed_tx, sealed) = mpsc::channel(SEALED_QUEUE_LIMIT);
    let (published_tx, _published) = watch::channel(Published::default());
    let actor = TypingActor::new(session.clone(), sealed_tx, published_tx);
    session.live_typing.install(commands.clone());
    let thread = thread::spawn(move || actor.run(command_rx));
    BareActor {
        commands,
        thread: Some(thread),
        sealed,
    }
}

impl BareActor {
    /// Round-trips a query behind everything already queued, so earlier wakes have run.
    fn sync(&self) -> usize {
        let (reply, received) = oneshot::channel();
        self.commands
            .send(Cmd::DisplayCount { reply })
            .expect("the actor is running");
        received.blocking_recv().expect("the actor replied")
    }
}

impl Drop for BareActor {
    fn drop(&mut self) {
        let _ = self.commands.send(Cmd::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn wait_sync(what: &str, ready: impl Fn() -> bool) {
    let started = std::time::Instant::now();
    while !ready() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Enabled-incarnation probe that does not consume a start: a seal for a conversation nothing else
/// has started returns the outbound generation.
fn incarnation_of(
    session: &Session,
    conversation: ConversationId,
    device: DeviceId,
) -> LiveEnableGeneration {
    session
        .client
        .seal_typing_signal_v2(
            conversation,
            device,
            TypingOriginV2::VaultDevice,
            None,
            TypingStateV2::Started,
            session.live_typing.clock(),
        )
        .unwrap()
        .expect("an enabled incarnation seals")
        .generation
}

/// DAR3-01: a blocked actor and many wakes leave exactly one Reevaluate queued; the flag clears
/// when the actor handles it.
#[test]
fn reevaluate_wakes_coalesce_while_the_actor_is_blocked() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let bare = spawn_bare_actor(&session);
    let (probe_tx, probe_rx) = std::sync::mpsc::channel();
    session.live_typing.install_status_probe(probe_tx);
    let (release, holder) = hold_store(&session);
    let (reply, blocked) = oneshot::channel();
    bare.commands
        .send(Cmd::SendTyping {
            conversation_id: conversation,
            state: TypingStateV2::Started,
            reply,
        })
        .unwrap();
    probe_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the actor never reached the Store");

    for _ in 0..100 {
        session.live_typing.request_reevaluate();
    }
    assert_eq!(
        session.live_typing.reevaluate_sends.load(Ordering::Acquire),
        1,
        "blocked wakes must queue exactly one Reevaluate"
    );

    release.send(()).unwrap();
    holder.join().unwrap();
    blocked.blocking_recv().unwrap();
    wait_sync("the queued Reevaluate to be handled", || {
        !session
            .live_typing
            .reevaluate_queued
            .load(Ordering::Acquire)
    });
    session.live_typing.request_reevaluate();
    assert_eq!(
        session.live_typing.reevaluate_sends.load(Ordering::Acquire),
        2,
        "a wake after handling was absorbed"
    );
    drop(bare);
}

/// DAR3-01: socket flaps while the actor is blocked produce one queued wake, and the final Up
/// starts a fresh incarnation (Up→Down→Up is not a single Up).
#[test]
fn socket_flaps_while_the_actor_is_blocked_coalesce_and_restart_the_incarnation() {
    let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let (first_conversation, second_conversation, third_conversation) =
        (conversation, ConversationId::new(), ConversationId::new());
    publish_gateway_conversations(
        &fixture,
        &session,
        &[first_conversation, second_conversation, third_conversation],
    );
    let device: DeviceId = fixture.binding.device_id.parse().unwrap();
    let bare = spawn_bare_actor(&session);
    session.live_typing.set_socket(true);
    wait_sync("the first socket to enable", || {
        session.client.set_typing_sharing(true).is_ok()
    });
    assert_eq!(bare.sync(), 0);
    let first = incarnation_of(&session, first_conversation, device);
    let wakes_before = session.live_typing.socket_wakes.load(Ordering::Acquire);

    let (probe_tx, probe_rx) = std::sync::mpsc::channel();
    session.live_typing.install_status_probe(probe_tx);
    let (release, holder) = hold_store(&session);
    let (reply, blocked) = oneshot::channel();
    bare.commands
        .send(Cmd::SendTyping {
            conversation_id: second_conversation,
            state: TypingStateV2::Started,
            reply,
        })
        .unwrap();
    probe_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the actor never reached the Store");

    for _ in 0..200 {
        session.live_typing.set_socket(false);
        session.live_typing.set_socket(true);
    }
    assert_eq!(
        session.live_typing.socket_wakes.load(Ordering::Acquire) - wakes_before,
        1,
        "socket flaps must queue exactly one wake"
    );

    release.send(()).unwrap();
    holder.join().unwrap();
    blocked.blocking_recv().unwrap();
    assert_eq!(bare.sync(), 0);
    let second = incarnation_of(&session, third_conversation, device);
    assert_ne!(first, second, "Up→Down→Up kept the old incarnation");
    assert!(session.client.set_typing_sharing(true).is_ok());
    drop(bare);
}

/// DAR3-01: flaps that end Down leave the core disabled and still queue one wake.
#[test]
fn socket_flaps_ending_down_disable_the_core() {
    let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let bare = spawn_bare_actor(&session);
    session.live_typing.set_socket(true);
    wait_sync("the socket to enable", || {
        session.client.set_typing_sharing(true).is_ok()
    });
    assert_eq!(bare.sync(), 0);
    let wakes_before = session.live_typing.socket_wakes.load(Ordering::Acquire);

    let (probe_tx, probe_rx) = std::sync::mpsc::channel();
    session.live_typing.install_status_probe(probe_tx);
    let (release, holder) = hold_store(&session);
    let (reply, blocked) = oneshot::channel();
    bare.commands
        .send(Cmd::SendTyping {
            conversation_id: conversation,
            state: TypingStateV2::Started,
            reply,
        })
        .unwrap();
    probe_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the actor never reached the Store");
    for _ in 0..200 {
        session.live_typing.set_socket(true);
        session.live_typing.set_socket(false);
    }
    assert_eq!(
        session.live_typing.socket_wakes.load(Ordering::Acquire) - wakes_before,
        1,
        "socket flaps must queue exactly one wake"
    );
    release.send(()).unwrap();
    holder.join().unwrap();
    blocked.blocking_recv().unwrap();
    assert_eq!(bare.sync(), 0);
    assert_eq!(
        session.client.set_typing_sharing(true),
        Err(LiveError::Disabled)
    );
    drop(bare);
}

async fn assert_wait_stays_pending_past_floor_until_delay_async<F>(
    session: &Session,
    delay: Duration,
    trigger: impl FnOnce() -> F,
) where
    F: std::future::Future<Output = ()>,
{
    let start = tokio::time::Instant::now();
    let (clock, receiver) = watch::channel(start);
    let sleep_until = |deadline| {
        let mut receiver = receiver.clone();
        async move {
            while *receiver.borrow_and_update() < deadline {
                receiver.changed().await.unwrap();
            }
        }
    };
    let wait = wait_or_cancel_with(session, delay, start, start, &sleep_until);
    tokio::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());
    trigger().await;
    assert!(futures_util::poll!(&mut wait).is_pending());
    clock.send_replace(start + Duration::from_secs(5));
    assert!(futures_util::poll!(&mut wait).is_pending());
    clock.send_replace(start + delay - Duration::from_millis(1));
    assert!(futures_util::poll!(&mut wait).is_pending());
    clock.send_replace(start + delay);
    assert_eq!(futures_util::poll!(&mut wait), std::task::Poll::Ready(true));
}

async fn assert_wait_stays_pending_past_floor_until_delay(
    session: &Session,
    delay: Duration,
    trigger: impl FnOnce(),
) {
    assert_wait_stays_pending_past_floor_until_delay_async(session, delay, || async move {
        trigger();
    })
    .await;
}

async fn assert_wait_wakes_at_floor_async<F>(
    session: &Session,
    delay: Duration,
    trigger: impl FnOnce() -> F,
) where
    F: std::future::Future<Output = ()>,
{
    let start = tokio::time::Instant::now();
    let (clock, receiver) = watch::channel(start);
    let sleep_until = |deadline| {
        let mut receiver = receiver.clone();
        async move {
            while *receiver.borrow_and_update() < deadline {
                receiver.changed().await.unwrap();
            }
        }
    };
    let wait = wait_or_cancel_with(session, delay, start, start, &sleep_until);
    tokio::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());
    trigger().await;
    assert!(futures_util::poll!(&mut wait).is_pending());
    clock.send_replace(start + Duration::from_millis(4_999));
    assert!(futures_util::poll!(&mut wait).is_pending());
    clock.send_replace(start + Duration::from_secs(5));
    assert_eq!(futures_util::poll!(&mut wait), std::task::Poll::Ready(true));
}

async fn assert_wait_wakes_at_floor(session: &Session, delay: Duration, trigger: impl FnOnce()) {
    assert_wait_wakes_at_floor_async(session, delay, || async move {
        trigger();
    })
    .await;
}

#[tokio::test]
async fn generic_notify_does_not_wake_live_context_while_backing_off_or_connected() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (_fixture, session, _) = real_supervisor_session(&origin);
    let delay = Duration::from_secs(30);

    // Clear any permit from session setup (`roster_refresh` runs inline before `start`).
    assert_wait_wakes_at_floor(&session, delay, || {}).await;

    // While backing off, generic `session.notify()` must not wake `live_context_wake`.
    assert_wait_stays_pending_past_floor_until_delay(&session, delay, || {
        for _ in 0..5 {
            session.notify();
        }
    })
    .await;

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::Text(
                serde_json::to_string(&LiveHelloV2::new()).unwrap().into(),
            ))
            .await
            .unwrap();
        while socket.next().await.is_some() {}
    });
    session.live_typing.set_suspend_ticks_enabled(false);
    start(session.clone());
    wait_for_live_enabled(&session, true).await;

    let sends_before = session.live_typing.reevaluate_sends.load(Ordering::Acquire);
    for _ in 0..10 {
        session.notify();
    }
    // Round-trip an actor command and yield so any supervisor wake would have fired.
    assert_eq!(display_count(&session).await, 0);
    sleep(Duration::from_millis(25)).await;
    assert_eq!(
        session.live_typing.reevaluate_sends.load(Ordering::Acquire),
        sends_before,
        "generic session.notify() must not trigger live_context_wake reevaluation"
    );

    // Explicit `notify_live_context_changed` wakes immediately while connected.
    session.notify_live_context_changed();
    wait_until("notify_live_context_changed to queue Reevaluate", || {
        session.live_typing.reevaluate_sends.load(Ordering::Acquire) > sends_before
    })
    .await;
    wait_until("queued Reevaluate to settle", || {
        !session
            .live_typing
            .reevaluate_queued
            .load(Ordering::Acquire)
    })
    .await;

    // `set_typing_sharing` wakes immediately while connected.
    let sends_before_sharing = session.live_typing.reevaluate_sends.load(Ordering::Acquire);
    set_typing_sharing_for_session(&session, false)
        .await
        .unwrap();
    wait_until("set_typing_sharing to queue Reevaluate", || {
        session.live_typing.reevaluate_sends.load(Ordering::Acquire) > sends_before_sharing
    })
    .await;
    wait_until("sharing Reevaluate to settle", || {
        !session
            .live_typing
            .reevaluate_queued
            .load(Ordering::Acquire)
    })
    .await;

    // `set_mismatch` wakes immediately and disables / re-enables live typing.
    let sends_before_mismatch = session.live_typing.reevaluate_sends.load(Ordering::Acquire);
    session.set_mismatch(true);
    wait_until("set_mismatch(true) to queue Reevaluate", || {
        session.live_typing.reevaluate_sends.load(Ordering::Acquire) > sends_before_mismatch
    })
    .await;
    wait_for_live_enabled(&session, false).await;

    let sends_before_clear = session.live_typing.reevaluate_sends.load(Ordering::Acquire);
    session.set_mismatch(false);
    wait_until("set_mismatch(false) to queue Reevaluate", || {
        session.live_typing.reevaluate_sends.load(Ordering::Acquire) > sends_before_clear
    })
    .await;
    wait_for_live_enabled(&session, true).await;

    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    server.abort();
}

#[tokio::test]
async fn publish_vault_summary_wakes_live_context_only_when_changed() {
    let (_fixture, session, _) = session_with_linked_eligible_gateway();
    let delay = Duration::from_secs(30);
    let first = crate::session::VaultSummary {
        epoch: 1,
        fingerprint: "fp-epoch-1".into(),
    };
    let next = crate::session::VaultSummary {
        epoch: 2,
        fingerprint: "fp-epoch-2".into(),
    };

    // Initial publication (None -> Some) wakes live_context_wake.
    assert_wait_wakes_at_floor(&session, delay, || {
        session.publish_vault_summary(first.clone());
    })
    .await;

    // Unchanged summary must NOT wake live_context_wake.
    assert_wait_stays_pending_past_floor_until_delay(&session, delay, || {
        session.publish_vault_summary(first.clone());
    })
    .await;

    // New vault epoch DOES wake live_context_wake.
    assert_wait_wakes_at_floor(&session, delay, || {
        session.publish_vault_summary(next);
    })
    .await;

    // Stale/regressing epoch is ignored and must NOT wake live_context_wake.
    assert_wait_stays_pending_past_floor_until_delay(&session, delay, || {
        session.publish_vault_summary(first);
    })
    .await;
}

#[tokio::test]
async fn real_context_changes_wake_backoff_at_attempt_floor() {
    let (_fixture, session, _) = real_supervisor_session("http://127.0.0.1:9");
    let delay = Duration::from_secs(30);
    // Drain the initial permit from setup's inline `roster_refresh`.
    assert_wait_wakes_at_floor(&session, delay, || {}).await;

    assert_wait_wakes_at_floor(&session, delay, || {
        session.set_mismatch(true);
    })
    .await;
    // Repeating the same mismatch value is a no-op and must not wake.
    assert_wait_stays_pending_past_floor_until_delay(&session, delay, || {
        session.set_mismatch(true);
    })
    .await;
    assert_wait_wakes_at_floor(&session, delay, || {
        session.set_mismatch(false);
    })
    .await;
    assert_wait_wakes_at_floor(&session, delay, || {
        session.notify_live_context_changed();
    })
    .await;

    // With an actor installed, `set_typing_sharing` wakes backoff too.
    let bare = spawn_bare_actor(&session);
    let start = tokio::time::Instant::now();
    let (clock, receiver) = watch::channel(start);
    let sleep_until = |deadline| {
        let mut receiver = receiver.clone();
        async move {
            while *receiver.borrow_and_update() < deadline {
                receiver.changed().await.unwrap();
            }
        }
    };
    let wait = wait_or_cancel_with(&session, delay, start, start, &sleep_until);
    tokio::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());
    set_typing_sharing_for_session(&session, false)
        .await
        .unwrap();
    assert!(futures_util::poll!(&mut wait).is_pending());
    clock.send_replace(start + Duration::from_millis(4_999));
    assert!(futures_util::poll!(&mut wait).is_pending());
    clock.send_replace(start + Duration::from_secs(5));
    assert_eq!(futures_util::poll!(&mut wait), std::task::Poll::Ready(true));
    drop(bare);
}

#[tokio::test]
async fn gateway_refresh_wakes_only_when_disconnected_or_without_actor() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (fixture, session, _) = real_supervisor_session(&origin);
    let delay = Duration::from_secs(30);
    // Drain setup's inline refresh permit.
    assert_wait_wakes_at_floor(&session, delay, || {}).await;

    // Inline path (no actor): unchanged refresh does not wake; changed refresh does.
    let unchanged = status_refresh(&session, &[&fixture.binding.device_id], true);
    assert_wait_stays_pending_past_floor_until_delay(&session, delay, || {
        apply_gateway_refresh_now(&session, &unchanged);
    })
    .await;
    let revoked_refresh = GatewayRefresh {
        revoked_device_ids: [fixture.binding.device_id.clone()].into_iter().collect(),
        rcs_roster_validated: false,
        rcs_live_roster: Vec::new(),
        ..status_refresh(&session, &[], false)
    };
    assert_wait_wakes_at_floor(&session, delay, || {
        apply_gateway_refresh_now(&session, &revoked_refresh);
    })
    .await;
    // Restore valid roster inline and drain permit.
    assert_wait_wakes_at_floor(&session, delay, || {
        apply_gateway_refresh_now(&session, &unchanged);
    })
    .await;

    // Actor path while disconnected (`socket_up == false`): unchanged refresh does not wake,
    // changed refresh wakes backoff.
    let bare = spawn_bare_actor(&session);
    let unchanged_while_disconnected =
        status_refresh(&session, &[&fixture.binding.device_id], true);
    assert_wait_stays_pending_past_floor_until_delay_async(&session, delay, || async {
        session
            .live_typing
            .submit_gateway_refresh(&session, unchanged_while_disconnected);
        assert_eq!(display_count(&session).await, 0);
    })
    .await;
    assert_wait_wakes_at_floor_async(&session, delay, || async {
        session
            .live_typing
            .submit_gateway_refresh(&session, revoked_refresh);
        assert_eq!(display_count(&session).await, 0);
    })
    .await;
    // Restore valid roster while disconnected (consumes wake).
    assert_wait_wakes_at_floor_async(&session, delay, || async {
        session
            .live_typing
            .submit_gateway_refresh(&session, unchanged);
        assert_eq!(display_count(&session).await, 0);
    })
    .await;
    drop(bare);

    // Connected supervisor path (`socket_up == true`): `apply_refresh` calls `self.reevaluate()`
    // directly and must NOT also fire `live_context_wake` (avoiding double reevaluation).
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        socket
            .send(Message::Text(
                serde_json::to_string(&LiveHelloV2::new()).unwrap().into(),
            ))
            .await
            .unwrap();
        while socket.next().await.is_some() {}
    });
    session.live_typing.set_suspend_ticks_enabled(false);
    start(session.clone());
    wait_for_live_enabled(&session, true).await;

    let sends_before = session.live_typing.reevaluate_sends.load(Ordering::Acquire);
    roster_refresh(&session, &fixture.binding.device_id, true);
    wait_for_live_enabled(&session, false).await;
    sleep(Duration::from_millis(25)).await;
    assert_eq!(
        session.live_typing.reevaluate_sends.load(Ordering::Acquire),
        sends_before,
        "connected apply_refresh must reevaluate inline without firing live_context_wake"
    );

    assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    server.abort();
}

#[tokio::test]
async fn drain_apply_wakes_live_context_only_when_records_apply() {
    let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
    let delay = Duration::from_secs(30);
    // Drain setup's inline refresh permit.
    assert_wait_wakes_at_floor(&session, delay, || {}).await;

    // Empty drain_apply must not wake `live_context_wake`.
    let start = tokio::time::Instant::now();
    let (clock, receiver) = watch::channel(start);
    let sleep_until = |deadline| {
        let mut receiver = receiver.clone();
        async move {
            while *receiver.borrow_and_update() < deadline {
                receiver.changed().await.unwrap();
            }
        }
    };
    let wait = wait_or_cancel_with(&session, delay, start, start, &sleep_until);
    tokio::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());
    assert!(!crate::sync::drain_apply(&session, 1).await.unwrap());
    clock.send_replace(start + Duration::from_secs(5));
    assert!(futures_util::poll!(&mut wait).is_pending());
    clock.send_replace(start + delay);
    assert_eq!(futures_util::poll!(&mut wait), std::task::Poll::Ready(true));

    // Ingesting a real RCS capability envelope and applying it DOES wake `live_context_wake`.
    let gateway: DeviceId = fixture.binding.device_id.parse().unwrap();
    let peer = peer_sender(&fixture, gateway, &[conversation]);
    let envelopes = upload(&peer.client);
    assert!(!envelopes.is_empty());
    for (index, envelope) in envelopes.iter().enumerate() {
        let cursor = peppy_client_core::Cursor(index as u64 + 1);
        let result = session.client.ingest(envelope, cursor).unwrap();
        assert!(matches!(
            result,
            peppy_client_core::IngestResult::Journaled | peppy_client_core::IngestResult::Duplicate
        ));
    }
    let start = tokio::time::Instant::now();
    let (clock, receiver) = watch::channel(start);
    let sleep_until = |deadline| {
        let mut receiver = receiver.clone();
        async move {
            while *receiver.borrow_and_update() < deadline {
                receiver.changed().await.unwrap();
            }
        }
    };
    let wait = wait_or_cancel_with(&session, delay, start, start, &sleep_until);
    tokio::pin!(wait);
    assert!(futures_util::poll!(&mut wait).is_pending());
    assert!(crate::sync::drain_apply(&session, 1).await.unwrap());
    clock.send_replace(start + Duration::from_millis(4_999));
    assert!(futures_util::poll!(&mut wait).is_pending());
    clock.send_replace(start + Duration::from_secs(5));
    assert_eq!(futures_util::poll!(&mut wait), std::task::Poll::Ready(true));
}
