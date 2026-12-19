//! Host integration tests over real client-core databases (SQLCipher) with an in-memory secure
//! store. `real_server_*` tests additionally run the actual server router over TCP against the
//! local PostgreSQL (and SeaweedFS for media); they are ignored unless explicitly requested.
use crate::{
    credentials::{
        ensure_database_key, parse_credential, store_credential, tests::credential_json,
        tests::TOKEN, Binding,
    },
    dto::GatewayView,
    media::tests::sample_png,
    secure_store::{MemoryStore, SecretStore},
    session::{open_session, DraftInput, Notifier, Session},
};
use peppy_client_core::{
    Client, ClientConfig, ComposeDraftUpdate, Cursor, DatabaseKey, DeviceId, Direction, Envelope,
    GatewayRoute, IncomingSms, KeyProfile, MmsAcquisitionInput, MmsSource, OutgoingSms,
    RcsCapabilityState, RcsEligibility, RcsEligibilityProjection, RcsLinkStatusEvent, Transport,
    VaultCheckHeader,
};
use peppy_crypto::{create_vault_check_header, derive_root_key};
use std::{
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[test]
fn restart_marker_preserves_visible_windows_and_backgrounds_hidden_windows() {
    assert!(!crate::restart_in_background(true));
    assert!(crate::restart_in_background(false));
}

pub const PHRASE: &str = "correct horse battery staple";

pub(crate) fn noop() -> Notifier {
    Arc::new(|| {})
}

#[test]
fn fresh_native_snapshot_is_locked_not_a_preview_identity() {
    let snapshot = crate::empty_snapshot(None);
    assert_eq!(snapshot.mode, "native");
    assert_eq!(snapshot.encryption.state, "locked");
    assert_eq!(snapshot.connection.error_code, Some("server-required"));
}

#[test]
fn app_lock_snapshot_prioritizes_checking_over_other_lock_states() {
    assert_eq!(
        crate::locked_snapshot(true, false).connection.error_code,
        Some("app-lock-checking")
    );
    assert_eq!(
        crate::locked_snapshot(false, false).connection.error_code,
        Some("secure-store-unavailable")
    );
    assert_eq!(
        crate::locked_snapshot(false, true).connection.error_code,
        Some("app-locked")
    );
}

#[test]
fn app_lock_actions_fail_closed_while_checking_or_storage_is_unavailable() {
    assert!(!crate::app_lock_actions_allowed(true, true));
    assert!(!crate::app_lock_actions_allowed(false, false));
    assert!(crate::app_lock_actions_allowed(false, true));
}

#[test]
fn app_lock_retry_never_rechecks_a_live_or_verified_session() {
    assert!(!crate::retry_app_lock_check_needed(false, false, true));
    assert!(!crate::retry_app_lock_check_needed(true, false, true));
    assert!(crate::retry_app_lock_check_needed(true, true, true));
    assert!(crate::retry_app_lock_check_needed(true, false, false));
}

#[test]
fn successful_app_lock_checks_allow_background_session_resume() {
    assert!(crate::app_lock_check_allows_session_resume(true));
    assert!(!crate::app_lock_check_allows_session_resume(false));
}

pub(crate) struct Fixture {
    pub dir: tempfile::TempDir,
    pub store: MemoryStore,
    pub binding: Binding,
    pub profile: KeyProfile,
    pub header: VaultCheckHeader,
}

pub(crate) fn fixture() -> Fixture {
    // Port 9 (discard) on loopback: nothing listens; these tests never touch the network.
    fixture_at("http://127.0.0.1:9")
}

pub(crate) fn fixture_at(origin: &str) -> Fixture {
    let vault = uuid::Uuid::new_v4();
    let device = uuid::Uuid::new_v4();
    let profile = KeyProfile::new(vault, 1).unwrap();
    let root = derive_root_key(PHRASE, &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
    let store = MemoryStore::default();
    let credential = parse_credential(&credential_json(
        origin,
        &vault.to_string(),
        &device.to_string(),
        TOKEN,
    ))
    .unwrap();
    store_credential(&store, &credential).unwrap();
    Fixture {
        dir: tempfile::tempdir().unwrap(),
        store,
        binding: credential.binding(),
        profile,
        header,
    }
}

pub(crate) fn open(f: &Fixture, binding: &Binding, epochs: &[u32]) -> Session {
    let session = open_deferred(f, binding, epochs);
    session
        .client
        .set_decoder_recovery_mode(peppy_client_core::DecoderRecoveryMode::Inline)
        .unwrap();
    while session.client.recover_decoder_page(256).unwrap().is_some() {}
    session
}

#[test]
fn reopened_session_restores_revoked_device_ids() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    let revoked = uuid::Uuid::new_v4().to_string();
    std::fs::write(
        session.data_dir.join("revoked-devices.json"),
        serde_json::to_vec(&vec![&revoked]).unwrap(),
    )
    .unwrap();
    drop(session);
    let reopened = open(&fixture, &fixture.binding, &[]);
    assert!(reopened
        .status
        .lock()
        .unwrap()
        .revoked_device_ids
        .contains(&revoked));
}

#[test]
fn reopened_session_rejects_invalid_revoked_device_cache() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    let path = session.data_dir.join("revoked-devices.json");
    drop(session);
    let too_many = serde_json::to_vec(&vec![uuid::Uuid::new_v4().to_string(); 1025]).unwrap();
    for bytes in [
        b"not json".to_vec(),
        vec![b' '; 64 * 1024 + 1],
        too_many,
        br#"["not-a-uuid"]"#.to_vec(),
    ] {
        std::fs::write(&path, bytes).unwrap();
        let reopened = open(&fixture, &fixture.binding, &[]);
        assert!(reopened
            .status
            .lock()
            .unwrap()
            .revoked_device_ids
            .is_empty());
    }
}

#[test]
fn reopened_session_prunes_revoked_cached_gateways() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    let revoked = uuid::Uuid::new_v4().to_string();
    let active = uuid::Uuid::new_v4().to_string();
    session.persist_gateways(&[
        gateway(&revoked, true, false),
        gateway(&active, true, false),
    ]);
    std::fs::write(
        session.data_dir.join("revoked-devices.json"),
        serde_json::to_vec(&vec![&revoked]).unwrap(),
    )
    .unwrap();
    drop(session);
    let reopened = open(&fixture, &fixture.binding, &[]);
    let status = reopened.status.lock().unwrap();
    assert_eq!(status.gateways.len(), 1);
    assert_eq!(status.gateways[0].id, active);
}

#[test]
fn oversized_revoked_roster_is_applied_without_overwriting_cache() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    let path = session.data_dir.join("revoked-devices.json");
    std::fs::write(&path, b"[]").unwrap();
    let mut devices = vec![serde_json::json!({
        "device_id": fixture.binding.device_id, "role": "device", "revoked": false
    })];
    devices.extend((0..1025).map(|_| {
        serde_json::json!({
            "device_id": uuid::Uuid::new_v4().to_string(), "role": "gateway", "revoked": true
        })
    }));
    crate::sync::apply_gateway_refresh(
        &session,
        &serde_json::from_value(serde_json::json!({"devices": devices})).unwrap(),
        &serde_json::from_value(serde_json::json!({"capabilities": []})).unwrap(),
    );
    assert_eq!(session.revoked_devices().len(), 1025);
    assert_eq!(std::fs::read(path).unwrap(), b"[]");
}

#[test]
fn later_gateway_refresh_replaces_stored_revocations() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    let old = uuid::Uuid::new_v4().to_string();
    let current = uuid::Uuid::new_v4().to_string();
    let capabilities = serde_json::from_value(serde_json::json!({"capabilities": []})).unwrap();
    for revoked in [&old, &current] {
        let devices = serde_json::from_value(serde_json::json!({"devices": [
            {"device_id": fixture.binding.device_id, "role": "device", "revoked": false},
            {"device_id": revoked, "role": "gateway", "revoked": true}
        ]}))
        .unwrap();
        crate::sync::apply_gateway_refresh(&session, &devices, &capabilities);
    }
    drop(session);
    let reopened = open(&fixture, &fixture.binding, &[]);
    assert_eq!(reopened.revoked_devices(), [current].into_iter().collect());
}

#[tokio::test]
async fn gateway_refresh_applies_devices_when_capabilities_fail() {
    use axum::{routing::get, Json, Router};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fixture = fixture_at(&format!("http://{}", listener.local_addr().unwrap()));
    let owner = uuid::Uuid::new_v4().to_string();
    let roster = serde_json::json!({"devices": [
        {"device_id": fixture.binding.device_id, "role": "device", "revoked": false},
        {"device_id": owner, "role": "owner", "kind": "android", "revoked": true}
    ]});
    let app = Router::new()
        .route(
            "/v1/devices",
            get(move || {
                let roster = roster.clone();
                async move { Json(roster) }
            }),
        )
        .route(
            "/v1/capabilities",
            get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let _server_guard = AbortOnDrop(server.abort_handle());
    let session = std::sync::Arc::new(open(&fixture, &fixture.binding, &[]));
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let owner_dir = tempfile::tempdir().unwrap();
    let owner_client = Client::open(
        ClientConfig {
            database_path: owner_dir.path().join("owner.db"),
            vault_id: fixture.binding.vault_id.parse().unwrap(),
            device_id: owner.parse().unwrap(),
        },
        DatabaseKey::new(&[3; 32]).unwrap(),
    )
    .unwrap();
    owner_client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    owner_client
        .set_server_compaction_state(true, true)
        .unwrap();
    owner_client.capture_contact_book(&serde_json::json!({
        "schema_version": 1,
        "book": {"id": "revoked-book", "owner_device_id": owner, "generation": "1", "state": "active", "region": "US"},
        "contacts": []
    }).to_string()).unwrap();
    while owner_client.seal_pending_batch(100).unwrap() > 0 {}
    for (index, envelope) in owner_client.pending_outbox().unwrap().iter().enumerate() {
        session
            .client
            .ingest(envelope, Cursor(index as u64 + 1))
            .unwrap();
    }
    session.client.apply_pending(100).unwrap();
    session.set_status(|status| status.gateways = vec![gateway(&owner, true, false)]);
    assert!(crate::sync::refresh_gateways(&session).await.is_err());
    assert!(session.revoked_devices().contains(&owner));
    assert!(session.gateways().0.is_empty());
    assert_eq!(
        crate::contacts::list_books(&session).unwrap()[0]["sourceRevoked"],
        true
    );
    drop(session);
    let reopened = open(&fixture, &fixture.binding, &[]);
    assert_eq!(
        crate::contacts::list_books(&reopened).unwrap()[0]["sourceRevoked"],
        true
    );
    server.abort();
}

#[tokio::test]
async fn older_gateway_refresh_cannot_overwrite_newer_roster() {
    use axum::{routing::get, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fixture = fixture_at(&format!("http://{}", listener.local_addr().unwrap()));
    let peer = uuid::Uuid::new_v4().to_string();
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let app = Router::new()
        .route(
            "/v1/devices",
            get({
                let calls = calls.clone();
                let own = fixture.binding.device_id.clone();
                let peer = peer.clone();
                move || {
                    let revoked = calls.fetch_add(1, Ordering::SeqCst) > 0;
                    let own = own.clone();
                    let peer = peer.clone();
                    async move {
                        Json(serde_json::json!({"devices": [
                            {"device_id": own, "role":"device", "revoked":false},
                            {"device_id": peer, "role":"gateway", "revoked":revoked}
                        ]}))
                    }
                }
            }),
        )
        .route(
            "/v1/capabilities",
            get({
                let entered = entered.clone();
                let release = release.clone();
                let calls = Arc::new(AtomicUsize::new(0));
                move || {
                    let first = calls.fetch_add(1, Ordering::SeqCst) == 0;
                    let entered = entered.clone();
                    let release = release.clone();
                    async move {
                        if first {
                            entered.notify_one();
                            release.notified().await;
                        }
                        Json(serde_json::json!({"capabilities":[]}))
                    }
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let _server_guard = AbortOnDrop(server.abort_handle());
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let older = tokio::spawn({
        let session = session.clone();
        async move { crate::sync::refresh_gateways(&session).await }
    });
    entered.notified().await;
    crate::sync::refresh_gateways(&session).await.unwrap();
    release.notify_one();
    older.await.unwrap().unwrap();
    assert!(session.revoked_devices().contains(&peer));
    assert!(session.gateways().0.is_empty());
    server.abort();
}

pub(crate) fn open_deferred(f: &Fixture, binding: &Binding, epochs: &[u32]) -> Session {
    open_session(f.dir.path(), &f.store, binding, epochs, noop()).unwrap()
}

pub(crate) fn input(
    id: &str,
    conversation: &str,
    text: &str,
    recipients: &[&str],
    revision: &str,
) -> DraftInput {
    serde_json::from_value(serde_json::json!({
        "id": id, "conversationId": conversation, "text": text, "recipientIds": recipients,
        "attachmentIds": [], "expectedRevision": revision, "revision": "ignored-extra-field"
    }))
    .unwrap()
}

pub(crate) fn routed(mut draft: DraftInput, gateway: &str, sim: &str) -> DraftInput {
    draft.gateway_id = Some(gateway.into());
    draft.sim_id = Some(sim.into());
    draft
}

#[test]
fn history_row_with_new_compose_intent_is_not_recipientless() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    unlock(&session, &fixture);
    let history = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+14155552671".into(),
            body: "history".into(),
            provider_message_id: Some("history-draft-flag".into()),
            imported: false,
        })
        .unwrap();
    let source = session.client.recipientless_compose_draft().unwrap();
    let moved = session
        .save_draft(&input(
            &source.draft_id.to_string(),
            &source.conversation_id.to_string(),
            "draft",
            &["+14155552671"],
            &source.revision.to_string(),
        ))
        .unwrap();
    assert_eq!(moved.conversation_id, history.conversation_id.to_string());

    let (snapshot, _) = session
        .snapshot(
            Some(&moved.conversation_id),
            None,
            crate::head(),
            None,
            crate::notifications::NotificationPreferences::default(),
        )
        .unwrap();
    let row = snapshot
        .conversations
        .iter()
        .find(|row| row.id == moved.conversation_id)
        .unwrap();
    assert!(!row.recipientless_draft);
    assert!(row.compose_intent);
    assert!(!row.draft_only);
    session
        .end_compose_intent(&peppy_desktop_api::compose::EndComposeIntentInput {
            id: moved.id.clone(),
            conversation_id: moved.conversation_id.clone(),
            expected_revision: moved.revision.clone(),
            return_to_conversation_id: None,
        })
        .unwrap();
    let (snapshot, _) = session
        .snapshot(
            Some(&moved.conversation_id),
            None,
            crate::head(),
            None,
            Default::default(),
        )
        .unwrap();
    let row = snapshot
        .conversations
        .iter()
        .find(|row| row.id == moved.conversation_id)
        .unwrap();
    assert!(!row.compose_intent);
    assert!(!row.draft_only);
}

#[test]
fn group_member_change_without_gateway_is_refused() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    unlock(&session, &fixture);
    let result = session
        .request_group_member_change(
            &peppy_desktop_api::group_member_change::GroupMemberChangeInput {
                conversation_id: uuid::Uuid::new_v4().to_string(),
                action: "add".into(),
                member: "+15555550100".into(),
            },
        )
        .unwrap();
    assert!(!result.accepted);
    assert_eq!(result.reason.as_deref(), Some("group_unavailable"));
}

/// A shared group linked to the carrier gateway through a candidate snapshot; returns its id.
fn linked_group_conversation(
    session: &Session,
    fixture: &Fixture,
) -> peppy_client_core::ConversationId {
    use serde_json::json;
    let conversation = peppy_client_core::ConversationId::new();
    session
        .client
        .queue_mms(
            peppy_client_core::OutgoingMms {
                conversation_id: conversation,
                recipients: vec!["+14155552671".into(), "+14155552672".into()],
                body: "history".into(),
                attachment_ids: vec![],
                subject: None,
            },
            peppy_protocol::GatewayRoute::Carrier {
                gateway_device_id: fixture.binding.device_id.parse().unwrap(),
                subscription_id: "sim".into(),
            },
        )
        .unwrap();
    let participants = [
        ("+14155550100", true),
        ("+14155552671", false),
        ("+14155552672", false),
    ]
    .into_iter()
    .map(|(number, own)| {
        json!({
            "participant_id": format!("p-{number}"), "identifier_type": 1,
            "raw_number": number, "formatted_number": number,
            "participant_id_present": true, "number_present": true,
            "visible": true, "self": own, "canonical_address": number,
            "canonical_address_present": true, "display_name": ""
        })
    })
    .collect::<Vec<_>>();
    let snapshot = json!({
        "code": "conversation_candidate_snapshot", "snapshot_token": "1:2:1",
        "generation": 1, "stream_epoch": 2, "revision": 1,
        "run_incarnation": "run", "pairing_evidence_id": "pairing", "complete": true,
        "conversations": [{
            "google_conversation_id": "group", "conversation_type": 2,
            "conversation_status": 1, "classification": "eligible", "group": true,
            "visible_non_self_count": 2, "last_message_ms": 1000,
            "participants": participants, "name": "Group", "is_group_chat": true,
            "read_only": false, "invisible_participant_count": 0, "member_digest": "digest"
        }]
    })
    .to_string();
    assert_eq!(
        session
            .client
            .ingest_group_candidates(&snapshot, 1000)
            .unwrap()
            .linked,
        1
    );
    conversation
}

/// Publishes the gateway roster and capabilities; `presence` marks the gateway as reporting in.
fn refresh_carrier_gateway(session: &Session, gateway_id: &str, presence: bool) {
    use serde_json::json;
    let mut device = json!({"device_id": gateway_id, "role": "gateway", "revoked": false});
    if presence {
        device["presence"] = json!({"state": "connected", "last_seen_age_seconds": 12});
    }
    crate::sync::apply_gateway_refresh(
        session,
        &serde_json::from_value(json!({"devices": [device]})).unwrap(),
        &serde_json::from_value(json!({"capabilities":[{"device_id":gateway_id,"simulator":false,
            "capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available","mms":"available"}]}}]}))
        .unwrap(),
    );
}

fn read_group(
    session: &Session,
    conversation: peppy_client_core::ConversationId,
) -> peppy_desktop_api::GroupView {
    session
        .snapshot(
            Some(&conversation.to_string()),
            None,
            crate::head(),
            None,
            Default::default(),
        )
        .unwrap()
        .0
        .conversations
        .into_iter()
        .find(|row| row.id == conversation.to_string())
        .unwrap()
        .group
        .unwrap()
}

#[test]
fn group_member_change_requires_current_gateway_for_projection_and_request() {
    use serde_json::json;
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    unlock(&session, &fixture);
    let conversation = linked_group_conversation(&session, &fixture);
    session
        .client
        .publish_group_member_change_capability(true)
        .unwrap();
    let input = peppy_desktop_api::group_member_change::GroupMemberChangeInput {
        conversation_id: conversation.to_string(),
        action: "add".into(),
        member: "+14155552673".into(),
    };
    let read_group = || read_group(&session, conversation);
    assert!(!read_group().can_change_members);
    let before = session.client.pending_outbox_count().unwrap();
    assert_eq!(
        session
            .request_group_member_change(&input)
            .unwrap()
            .reason
            .as_deref(),
        Some("group_unavailable")
    );
    assert_eq!(session.client.pending_outbox_count().unwrap(), before);
    let gateway_id = &fixture.binding.device_id;
    let refresh = |revoked| {
        crate::sync::apply_gateway_refresh(
            &session,
            &serde_json::from_value(json!({"devices":[{"device_id":gateway_id,"role":"gateway","revoked":revoked}]})).unwrap(),
            &serde_json::from_value(json!({"capabilities":[{"device_id":gateway_id,"simulator":false,
                "capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available","mms":"available"}]}}]})).unwrap(),
        );
    };
    refresh(false);
    assert!(read_group().can_change_members);
    refresh(true);
    assert!(!read_group().can_change_members);
    let before = session.client.pending_outbox_count().unwrap();
    assert_eq!(
        session
            .request_group_member_change(&input)
            .unwrap()
            .reason
            .as_deref(),
        Some("group_unavailable")
    );
    assert_eq!(session.client.pending_outbox_count().unwrap(), before);
}

#[test]
fn group_name_change_follows_the_live_owner_gateway() {
    use peppy_desktop_api::group_name_change::GroupNameChangeInput;
    use peppy_desktop_api::GroupNameChangeUnavailableReason as Reason;
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    unlock(&session, &fixture);
    let conversation = linked_group_conversation(&session, &fixture);
    session
        .client
        .publish_group_name_change_capability(true)
        .unwrap();
    let gateway_id = fixture.binding.device_id.clone();
    let input = GroupNameChangeInput {
        conversation_id: conversation.to_string(),
        name: "Family".into(),
    };
    let pending = || session.client.pending_outbox_count().unwrap();

    // The owner is cached as reachable, but the socket is down: nothing may be requested.
    session.set_status(|status| status.live = false);
    refresh_carrier_gateway(&session, &gateway_id, true);
    let group = read_group(&session, conversation);
    assert!(!group.can_change_name);
    assert_eq!(group.name_change_unavailable_reason, Some(Reason::Offline));
    let before = pending();
    let refused = session.request_group_name_change(&input).unwrap();
    assert!(!refused.accepted);
    assert_eq!(refused.reason.as_deref(), Some("link_unavailable"));
    assert_eq!(pending(), before);

    // Connected with the owner reporting in: the rename is accepted and shown as sending.
    session.set_status(|status| {
        status.live = true;
        status.rcs_roster_validated = true;
    });
    let group = read_group(&session, conversation);
    assert!(group.can_change_name);
    assert_eq!(group.name_change_unavailable_reason, None);
    let accepted = session.request_group_name_change(&input).unwrap();
    assert!(accepted.accepted);
    let group = read_group(&session, conversation);
    assert_eq!(group.name_change.as_ref().unwrap().state, "sending");
    assert!(!group.can_change_name);
    assert_eq!(group.name_change_unavailable_reason, Some(Reason::Busy));

    // A dropped socket outranks the in-flight request, and blocks a second one.
    session.set_status(|status| status.live = false);
    let group = read_group(&session, conversation);
    assert_eq!(group.name_change_unavailable_reason, Some(Reason::Offline));
    let refused = session.request_group_name_change(&input).unwrap();
    assert_eq!(refused.reason.as_deref(), Some("link_unavailable"));

    // A sending request cannot be dismissed locally.
    let request_id = accepted.request_id.as_deref().unwrap();
    assert!(session.dismiss_group_name_change(request_id).is_err());
}

#[test]
fn personal_nickname_projects_without_renaming_the_conversation() {
    use serde_json::json;
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    unlock(&session, &fixture);
    let draft = session
        .save_draft(
            &serde_json::from_value(json!({
                "id": "nickname-draft", "conversationId": "", "text": "",
                "recipientIds": ["+15555550100"], "attachmentIds": [], "expectedRevision": "0"
            }))
            .unwrap(),
        )
        .unwrap();
    let conversation = draft
        .conversation_id
        .parse::<peppy_client_core::ConversationId>()
        .unwrap();
    session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: Some(conversation),
            sender_address: "+15555550100".into(),
            body: "hello".into(),
            provider_message_id: Some("nickname-1".into()),
            imported: false,
        })
        .unwrap();
    let id = conversation.to_string();
    let read_row = || {
        session
            .snapshot(Some(&id), None, crate::head(), None, Default::default())
            .unwrap()
            .0
            .conversations
            .into_iter()
            .find(|row| row.id == id)
            .unwrap()
    };
    let plugin_title = || {
        session
            .plugin_conversation_page(0, 50)
            .unwrap()
            .rows
            .into_iter()
            .find(|row| row.id == id)
            .unwrap()
            .title
    };
    let original = read_row();
    let original_title = plugin_title();
    assert_eq!(original.nickname, None);

    session
        .set_conversation_nickname(&id, Some("Mom".into()))
        .unwrap();
    let named = read_row();
    assert_eq!(named.nickname.as_deref(), Some("Mom"));
    assert_eq!(named.name, original.name);
    assert_eq!(plugin_title(), "Mom");

    let refused = session
        .set_conversation_nickname("not-a-conversation", Some("Nope".into()))
        .unwrap_err();
    assert_eq!(refused.code, "invalid-request");

    session.set_conversation_nickname(&id, None).unwrap();
    let cleared = read_row();
    assert_eq!(cleared.nickname, None);
    assert_eq!(cleared.name, original.name);
    assert_eq!(plugin_title(), original_title);
}

pub(crate) fn gateway(id: &str, sms: bool, mms: bool) -> GatewayView {
    GatewayView {
        id: id.into(),
        name: "Test SIM".into(),
        sim_id: "sim-1".into(),
        online: false,
        simulated: true,
        supports_sms: sms,
        supports_mms: mms,
        availability: peppy_desktop_api::GatewayAvailability::Unknown,
        setting_up: false,
        last_seen_age_seconds: None,
        presence: None,
        wake_route: false,
        capability_note: None,
        mms_content_version: mms.then_some(2),
        mms_max_bytes: mms.then_some(300 * 1024),
        mms_limit_source: mms.then_some("fallback".into()),
        mms_max_recipients: mms.then_some(20),
    }
}

#[test]
fn native_snapshot_projects_current_rcs_only_for_the_selected_existing_conversation() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    unlock(&session, &fixture);
    let conversation = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550101".into(),
            body: "message".into(),
            provider_message_id: Some("rcs-snapshot".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    let gateway_id = uuid::Uuid::new_v4().to_string();
    let gateway_device_id = gateway_id.parse().unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap();
    let gateway_dir = tempfile::tempdir().unwrap();
    let gateway_client = Client::open(
        ClientConfig {
            database_path: gateway_dir.path().join("gateway.db"),
            vault_id: fixture.binding.vault_id.parse().unwrap(),
            device_id: gateway_device_id,
        },
        DatabaseKey::new(&[3; 32]).unwrap(),
    )
    .unwrap();
    gateway_client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    gateway_client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &[RcsEligibilityProjection {
                conversation_id: conversation,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 1,
                mapping_revision: 1,
                observed_at_ms: now,
                gateway_device_id,
            }],
            now,
        )
        .unwrap();
    for (index, envelope) in gateway_client.pending_outbox().unwrap().iter().enumerate() {
        session
            .client
            .ingest(envelope, Cursor(index as u64 + 1))
            .unwrap();
    }
    session.client.apply_pending(100).unwrap();
    let mut gateway_view = gateway(&gateway_id, true, false);
    gateway_view.simulated = false;
    session.set_status(|status| {
        status.gateways = vec![gateway_view];
    });
    let cached_snapshot = session
        .snapshot(
            Some(&conversation.to_string()),
            None,
            crate::head(),
            None,
            Default::default(),
        )
        .unwrap()
        .0;
    assert!(cached_snapshot.rcs_status.is_none());

    let active_roster = serde_json::json!({"devices":[
        {"device_id":fixture.binding.device_id,"role":"device","revoked":false},
        {"device_id":gateway_id,"role":"gateway","revoked":false}
    ]});
    let active_capabilities = serde_json::json!({"capabilities":[{
        "device_id":gateway_id,"simulator":false,
        "capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available","mms":"unavailable"}]}
    }]});
    crate::sync::apply_gateway_refresh(
        &session,
        &serde_json::from_value(active_roster).unwrap(),
        &serde_json::from_value(active_capabilities.clone()).unwrap(),
    );
    session
        .begin_compose_intent(&peppy_desktop_api::compose::BeginComposeIntentInput {
            conversation_id: conversation.to_string(),
            recipient_ids: vec!["+15555550101".into()],
        })
        .unwrap();
    let outbox_before_snapshot = session.client.pending_outbox_count().unwrap();

    let snapshot = session
        .snapshot(
            Some(&conversation.to_string()),
            None,
            crate::head(),
            None,
            Default::default(),
        )
        .unwrap()
        .0;
    let row = snapshot
        .conversations
        .iter()
        .find(|row| row.id == conversation.to_string())
        .unwrap();
    assert!(row.compose_intent);
    assert!(!row.draft_only);
    let rcs = snapshot.rcs_status.unwrap();
    assert_eq!(rcs.gateways[0].gateway_id, gateway_id);
    assert_eq!(
        rcs.eligibilities[0].conversation_id,
        conversation.to_string()
    );
    assert_eq!(
        rcs.eligibilities[0].eligibility,
        peppy_desktop_api::RcsEligibilityState::Eligible
    );

    let missing_self = serde_json::json!({"devices":[
        {"device_id":gateway_id,"role":"gateway","revoked":false}
    ]});
    crate::sync::apply_gateway_refresh(
        &session,
        &serde_json::from_value(missing_self).unwrap(),
        &serde_json::from_value(active_capabilities.clone()).unwrap(),
    );
    assert!(session
        .snapshot(
            Some(&conversation.to_string()),
            None,
            crate::head(),
            None,
            Default::default()
        )
        .unwrap()
        .0
        .rcs_status
        .is_none());

    let revoked_self = serde_json::json!({"devices":[
        {"device_id":fixture.binding.device_id,"role":"device","revoked":true},
        {"device_id":gateway_id,"role":"gateway","revoked":false}
    ]});
    crate::sync::apply_gateway_refresh(
        &session,
        &serde_json::from_value(revoked_self).unwrap(),
        &serde_json::from_value(active_capabilities.clone()).unwrap(),
    );
    assert!(session
        .snapshot(
            Some(&conversation.to_string()),
            None,
            crate::head(),
            None,
            Default::default()
        )
        .unwrap()
        .0
        .rcs_status
        .is_none());

    let revoked_gateway = serde_json::json!({"devices":[
        {"device_id":fixture.binding.device_id,"role":"device","revoked":false},
        {"device_id":gateway_id,"role":"gateway","revoked":true}
    ]});
    crate::sync::apply_gateway_refresh(
        &session,
        &serde_json::from_value(revoked_gateway).unwrap(),
        &serde_json::from_value(active_capabilities).unwrap(),
    );
    assert!(session
        .snapshot(
            Some(&conversation.to_string()),
            None,
            crate::head(),
            None,
            Default::default()
        )
        .unwrap()
        .0
        .rcs_status
        .is_none());
    let active_roster = serde_json::json!({"devices":[
        {"device_id":fixture.binding.device_id,"role":"device","revoked":false},
        {"device_id":gateway_id,"role":"gateway","revoked":false}
    ]});
    let active_capabilities = serde_json::json!({"capabilities":[{
        "device_id":gateway_id,"simulator":false,
        "capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available","mms":"unavailable"}]}
    }]});
    crate::sync::apply_gateway_refresh(
        &session,
        &serde_json::from_value(active_roster).unwrap(),
        &serde_json::from_value(active_capabilities).unwrap(),
    );
    for invalid_conversation in [
        uuid::Uuid::new_v4().to_string(),
        "not-a-conversation".into(),
    ] {
        let snapshot = session
            .snapshot(
                Some(&invalid_conversation),
                None,
                crate::head(),
                None,
                Default::default(),
            )
            .unwrap()
            .0;
        assert!(snapshot.rcs_status.unwrap().eligibilities.is_empty());
    }
    assert_eq!(
        session.client.pending_outbox_count().unwrap(),
        outbox_before_snapshot
    );
}

#[test]
fn native_snapshot_does_not_project_rcs_eligibility_for_an_implicit_draft_only_selection() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    unlock(&session, &fixture);
    let draft = session
        .save_draft(&input("new", "", "draft", &["+15555550101"], "0"))
        .unwrap();
    let conversation = draft.conversation_id.parse().unwrap();
    let gateway_id = fixture.binding.device_id.clone();
    let gateway_device_id = gateway_id.parse().unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap();
    session
        .client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &[RcsEligibilityProjection {
                conversation_id: conversation,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 1,
                mapping_revision: 1,
                observed_at_ms: now,
                gateway_device_id,
            }],
            now,
        )
        .unwrap();
    let mut gateway_view = gateway(&gateway_id, true, false);
    gateway_view.simulated = false;
    session.set_status(|status| {
        status.gateways = vec![gateway_view];
        status.rcs_roster_validated = true;
    });
    let outbox_before_snapshot = session.client.pending_outbox_count().unwrap();

    let snapshot = session
        .snapshot(None, None, crate::head(), None, Default::default())
        .unwrap()
        .0;

    assert!(snapshot.rcs_status.unwrap().eligibilities.is_empty());
    assert_eq!(
        session.client.pending_outbox_count().unwrap(),
        outbox_before_snapshot
    );
}

#[test]
fn native_snapshot_hides_rcs_status_unless_encryption_is_displayed_unlocked() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    unlock(&session, &fixture);
    let draft = session
        .save_draft(&input("new", "", "draft", &["+15555550101"], "0"))
        .unwrap();
    let conversation = draft.conversation_id.parse().unwrap();
    let gateway_id = fixture.binding.device_id.clone();
    let gateway_device_id = gateway_id.parse().unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap();
    session
        .client
        .publish_rcs_capability(
            &RcsLinkStatusEvent {
                gateway_device_id,
                state: RcsCapabilityState::Linked,
                availability: true,
                health: true,
                phone_responsive: true,
                observed_at_ms: now,
                capability_revision: 1,
                feature_bits: 1,
                linked_since_ms: Some(now),
            },
            &[RcsEligibilityProjection {
                conversation_id: conversation,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 1,
                mapping_revision: 1,
                observed_at_ms: now,
                gateway_device_id,
            }],
            now,
        )
        .unwrap();
    let mut gateway_view = gateway(&gateway_id, true, false);
    gateway_view.simulated = false;
    session.set_status(|status| {
        status.gateways = vec![gateway_view];
        status.rcs_roster_validated = true;
    });
    let rcs_status = || {
        session
            .snapshot(None, None, crate::head(), None, Default::default())
            .unwrap()
            .0
            .rcs_status
    };

    assert!(
        rcs_status().is_some(),
        "unlocked positive control must keep rcs_status"
    );

    session
        .mismatch
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(rcs_status().is_none(), "mismatch must hide rcs_status");
    session
        .mismatch
        .store(false, std::sync::atomic::Ordering::Relaxed);

    let active_epoch = session.client.key_status().unwrap().active_epoch.unwrap();
    session.set_status(|status| {
        status.vault = Some(crate::session::VaultSummary {
            epoch: active_epoch + 1,
            fingerprint: "synthetic-fingerprint".into(),
        });
    });
    assert!(
        rcs_status().is_none(),
        "server-ahead epoch must hide rcs_status"
    );
}

fn assert_sanitized(json: &str, dir: &Path) {
    for forbidden in [
        TOKEN,
        "file_key",
        "fileKey",
        "deviceToken",
        "db-key",
        "sqlcipher",
        ".ppss",
    ] {
        assert!(!json.contains(forbidden), "snapshot leaked {forbidden}");
    }
    assert!(
        !json.contains(&dir.to_string_lossy().to_string()),
        "snapshot leaked a local path"
    );
}

pub(crate) fn unlock(session: &Session, fixture: &Fixture) {
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
}

/// Envelopes `client` queued after `before` was read. Each device publishes its
/// `network_records_capability` record once per epoch when keys are installed (ADR A4), so a test
/// that asserts what an action queued takes `before` after setup and does not count that record.
pub(crate) fn queued_since(client: &Client, before: &[Envelope]) -> Vec<Envelope> {
    client
        .pending_outbox()
        .unwrap()
        .into_iter()
        .filter(|envelope| {
            before
                .iter()
                .all(|queued| queued.envelope_id != envelope.envelope_id)
        })
        .collect()
}

pub(crate) fn finish_decoder_recovery(session: &Session) {
    while session.client.recover_decoder_page(256).unwrap().is_some() {}
}

fn completed_mms(
    session: &Session,
    source_id: &str,
    thread_id: &str,
    direction: Direction,
    sender: Option<&str>,
    recipients: &[&str],
    attachments: Vec<peppy_client_core::AttachmentId>,
) -> peppy_client_core::ConversationId {
    let acquisition = session
        .client
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "desktop-native-test".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: source_id.into(),
                provider_thread_id: Some(thread_id.into()),
            },
            direction,
            sender_address: sender.map(str::to_owned),
            recipients: recipients.iter().map(|value| (*value).into()).collect(),
            subject: None,
            body: "existing MMS".into(),
            imported: false,
            observed_at_ms: 1,
            provider_read: None,
            transaction_id: None,
        })
        .unwrap();
    for (index, attachment) in attachments.into_iter().enumerate() {
        session
            .client
            .set_mms_acquisition_part(
                &acquisition.acquisition_id,
                &format!("part-{index}"),
                attachment,
            )
            .unwrap();
    }
    session
        .client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap()
        .conversation_id
}

#[test]
fn media_pages_do_not_omit_items_when_preview_budget_is_exhausted() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    unlock(&session, &fixture);
    let source = fixture.dir.path().join("media-page.png");
    std::fs::write(&source, sample_png(1, 1)).unwrap();
    let mut conversation = None;
    for index in 0..13 {
        let attachment = session.prepare_attachment(&source).unwrap();
        conversation = Some(completed_mms(
            &session,
            &format!("media-page-{index}"),
            "media-page-thread",
            Direction::Incoming,
            Some("+12025550123"),
            &[],
            vec![attachment.id.parse().unwrap()],
        ));
    }
    let first = session.media_page(conversation.unwrap(), None, 40).unwrap();
    assert_eq!(first.items.len(), 12);
    let cursor = first
        .next_cursor
        .as_ref()
        .map(|cursor| peppy_client_core::MediaCursor {
            sort_at_ms: cursor.sort_at_ms.parse().unwrap(),
            local_order: cursor.local_order.parse().unwrap(),
            message_id: cursor.message_id.parse().unwrap(),
            attachment_position: cursor.attachment_position,
        });
    let second = session
        .media_page(conversation.unwrap(), cursor.as_ref(), 40)
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert!(second.next_cursor.is_none());
}

#[test]
fn snapshot_and_history_emit_v3_thumbnail_metadata_without_promoting_the_original() {
    let fixture = fixture();
    let session = open(&fixture, &fixture.binding, &[]);
    unlock(&session, &fixture);
    let original_path = fixture.dir.path().join("timeline-original.png");
    let thumbnail_path = fixture.dir.path().join("timeline-thumbnail.png");
    std::fs::write(&original_path, sample_png(2, 2)).unwrap();
    std::fs::write(&thumbnail_path, sample_png(1, 1)).unwrap();
    let original = session.prepare_attachment(&original_path).unwrap();
    let thumbnail = session.prepare_attachment(&thumbnail_path).unwrap();
    let acquisition = session
        .client
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "desktop-native-test".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: "timeline-v3".into(),
                provider_thread_id: Some("timeline-v3-thread".into()),
            },
            direction: Direction::Incoming,
            sender_address: Some("+12025550123".into()),
            recipients: vec![],
            subject: None,
            body: "timeline v3".into(),
            imported: false,
            observed_at_ms: 1,
            provider_read: None,
            transaction_id: None,
        })
        .unwrap();
    let original_id = original.id.parse().unwrap();
    let thumbnail_id = thumbnail.id.parse().unwrap();
    session
        .client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "original", original_id)
        .unwrap();
    session
        .client
        .set_mms_acquisition_part_metadata(
            &acquisition.acquisition_id,
            "original",
            Some(2),
            Some(2),
            None,
            Some(thumbnail_id),
        )
        .unwrap();
    session
        .client
        .mark_attachment_uploaded(thumbnail_id, &uuid::Uuid::new_v4().to_string())
        .unwrap();
    // A receiving device has local ciphertext but has never populated this process's preview
    // cache. Eligibility is keyed by the original attachment, not this thumbnail ID.
    session.invalidate_cached_attachment(&thumbnail_id);
    let conversation = session
        .client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap()
        .conversation_id;
    let later = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: Some(conversation),
            sender_address: "+12025550123".into(),
            body: "later".into(),
            provider_message_id: Some("timeline-v3-later".into()),
            imported: false,
        })
        .unwrap();
    let (snapshot, _) = session
        .snapshot(
            Some(&conversation.to_string()),
            None,
            crate::head(),
            None,
            crate::notifications::NotificationPreferences::default(),
        )
        .unwrap();
    let attachment = snapshot.conversations[0]
        .messages
        .iter()
        .find_map(|message| message.attachments.first())
        .unwrap();
    assert_ne!(
        attachment.state,
        peppy_desktop_api::AttachmentStateDto::Ready
    );
    assert!(attachment.preview_url.is_none());
    let thumbnail = attachment
        .media_meta
        .as_ref()
        .and_then(|meta| meta.thumbnail.as_ref())
        .unwrap();
    assert_eq!(
        thumbnail.state,
        peppy_desktop_api::AttachmentStateDto::Ready
    );
    assert!(thumbnail
        .preview_url
        .as_deref()
        .is_some_and(|url| url.starts_with("data:image/png;base64,")));

    session.invalidate_cached_attachment(&thumbnail_id);
    let message_id = session
        .client
        .messages(conversation)
        .unwrap()
        .into_iter()
        .find(|message| {
            message
                .payload
                .record
                .attachments
                .iter()
                .any(|attachment| attachment.attachment_id == original_id)
        })
        .unwrap()
        .payload
        .record
        .message_id
        .to_string();
    let hydrated = session
        .hydrate_media_preview(&message_id, &original.id)
        .unwrap();
    assert_eq!(hydrated.id, original.id);
    assert!(hydrated
        .media_meta
        .as_ref()
        .and_then(|metadata| metadata.thumbnail.as_ref())
        .and_then(|thumbnail| thumbnail.preview_url.as_deref())
        .is_some_and(|url| url.starts_with("data:image/png;base64,")));
    assert!(hydrated.preview_url.is_none());
    assert_eq!(
        session
            .hydrate_media_preview(&later.message_id.to_string(), &original.id)
            .err()
            .unwrap()
            .code,
        "not-found"
    );
    assert_eq!(
        session
            .hydrate_media_preview(&uuid::Uuid::new_v4().to_string(), &original.id)
            .err()
            .unwrap()
            .code,
        "not-found"
    );

    let history = session
        .history_page(&conversation.to_string(), &later.message_id.to_string())
        .unwrap();
    let history_attachment = &history.messages[0].attachments[0];
    assert_ne!(
        history_attachment.state,
        peppy_desktop_api::AttachmentStateDto::Ready
    );
    assert_eq!(
        history_attachment
            .media_meta
            .as_ref()
            .and_then(|meta| meta.thumbnail.as_ref())
            .unwrap()
            .state,
        peppy_desktop_api::AttachmentStateDto::Ready
    );
}

fn set_gateway(session: &Session, mut route: GatewayView) {
    route.sim_id = "sim-1".into();
    session.set_status(|status| {
        status.gateways = vec![route];
        status.gateways_known = true;
    });
}

fn stored_revision(session: &Session, id: &str) -> String {
    session
        .client
        .compose_draft(id.parse().unwrap())
        .unwrap()
        .unwrap()
        .revision
        .to_string()
}

#[test]
fn a_text_reply_in_a_one_to_one_mms_thread_is_plain_text_and_needs_no_mms_capability() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let conversation = completed_mms(
        &session,
        "existing-single",
        "thread-single",
        Direction::Outgoing,
        None,
        &["+15555550101"],
        vec![],
    );
    let draft = session
        .save_draft(&input(
            "draft-new",
            &conversation.to_string(),
            "reply",
            &["+15555550101"],
            "0",
        ))
        .unwrap();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    let mut v1 = gateway(&gateway_id, true, true);
    v1.mms_content_version = Some(1);
    set_gateway(&session, v1);
    let send = routed(
        input(&draft.id, &draft.conversation_id, "", &[], &draft.revision),
        &gateway_id,
        "sim-1",
    );

    assert!(session.send_draft(&send).unwrap().accepted);

    assert_eq!(
        session
            .client
            .messages(conversation)
            .unwrap()
            .last()
            .unwrap()
            .payload
            .transport,
        Transport::Sms
    );
}

#[test]
fn latest_sms_after_historical_mms_uses_legacy_sms_route() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let conversation = completed_mms(
        &session,
        "historical-mms",
        "thread-latest-sms",
        Direction::Outgoing,
        None,
        &["+15555550101"],
        vec![],
    );
    session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: Some(conversation),
            sender_address: "+15555550101".into(),
            body: "newer SMS".into(),
            provider_message_id: Some("latest-sms".into()),
            imported: false,
        })
        .unwrap();
    let draft = session
        .save_draft(&input(
            "draft-new",
            &conversation.to_string(),
            "SMS reply",
            &["+15555550101"],
            "0",
        ))
        .unwrap();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    set_gateway(&session, gateway(&gateway_id, true, false));
    assert!(
        session
            .send_draft(&routed(
                input(&draft.id, &draft.conversation_id, "", &[], &draft.revision),
                &gateway_id,
                "sim-1",
            ))
            .unwrap()
            .accepted
    );
    assert_eq!(
        session
            .client
            .messages(conversation)
            .unwrap()
            .last()
            .unwrap()
            .payload
            .transport,
        Transport::Sms
    );
}

#[test]
fn inferred_group_recipients_are_v1_denied_before_draft_cas() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let conversation = completed_mms(
        &session,
        "existing-group",
        "thread-group",
        Direction::Outgoing,
        None,
        &["+15555550101", "+15555550102"],
        vec![],
    );
    let draft_id = session
        .client
        .create_compose_draft(Some(conversation))
        .unwrap()
        .draft_id;
    let draft = session
        .client
        .save_compose_draft(
            draft_id,
            0,
            ComposeDraftUpdate {
                group_name: None,
                text: "group reply".into(),
                recipients: vec![],
                attachment_ids: vec![],
                route: None,
            },
        )
        .unwrap();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    let mut v1 = gateway(&gateway_id, true, true);
    v1.mms_content_version = Some(1);
    set_gateway(&session, v1);
    let error = session
        .send_draft(&routed(
            input(
                &draft_id.to_string(),
                &conversation.to_string(),
                "",
                &[],
                &draft.revision.to_string(),
            ),
            &gateway_id,
            "sim-1",
        ))
        .unwrap_err();
    assert_eq!(error.code, "mms-unsupported");
    assert_eq!(
        stored_revision(&session, &draft_id.to_string()),
        draft.revision.to_string()
    );
}

#[test]
fn mms_route_recipient_and_byte_limits_refuse_without_revision_changes() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let gateway_id = uuid::Uuid::new_v4().to_string();
    let mut limited = gateway(&gateway_id, true, true);
    limited.mms_max_recipients = Some(2);
    limited.mms_max_bytes = Some(2);
    set_gateway(&session, limited);

    let recipients = session
        .save_draft(&input(
            "draft-new",
            "",
            "x",
            &["+15555550101", "+15555550102", "+15555550103"],
            "0",
        ))
        .unwrap();
    let recipients_error = session
        .send_draft(&routed(
            input(&recipients.id, "", "", &[], &recipients.revision),
            &gateway_id,
            "sim-1",
        ))
        .unwrap_err();
    assert_eq!(recipients_error.code, "mms-too-many-recipients");
    assert_eq!(
        stored_revision(&session, &recipients.id),
        recipients.revision
    );

    let oversized = session
        .save_draft(&input(
            "draft-new",
            "",
            "abc",
            &["+15555550101", "+15555550102"],
            "0",
        ))
        .unwrap();
    let size_error = session
        .send_draft(&routed(
            input(&oversized.id, "", "", &[], &oversized.revision),
            &gateway_id,
            "sim-1",
        ))
        .unwrap_err();
    assert_eq!(size_error.code, "mms-too-large");
    assert_eq!(stored_revision(&session, &oversized.id), oversized.revision);
}

#[test]
fn legacy_single_recipient_sms_still_sends_on_sms_only_route() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let gateway_id = uuid::Uuid::new_v4().to_string();
    set_gateway(&session, gateway(&gateway_id, true, false));
    let draft = session
        .save_draft(&input(
            "draft-new",
            "",
            "legacy SMS",
            &["+15555550101"],
            "0",
        ))
        .unwrap();
    assert!(
        session
            .send_draft(&routed(
                input(&draft.id, "", "", &[], &draft.revision),
                &gateway_id,
                "sim-1",
            ))
            .unwrap()
            .accepted
    );
}

#[test]
fn incoming_group_without_known_self_sends_to_all_participants() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let conversation = completed_mms(
        &session,
        "incoming-group",
        "thread-incoming-group",
        Direction::Incoming,
        Some("+15555550101"),
        &["+15555550100", "+15555550102"],
        vec![],
    );
    let before = session.client.mms_reply_context(conversation).unwrap();
    assert_eq!(
        before.recipients,
        vec!["+15555550101", "+15555550100", "+15555550102"]
    );
    let draft_id = session
        .client
        .create_compose_draft(Some(conversation))
        .unwrap()
        .draft_id;
    let draft = session
        .client
        .save_compose_draft(
            draft_id,
            0,
            ComposeDraftUpdate {
                group_name: None,
                text: "reply".into(),
                recipients: vec![],
                attachment_ids: vec![],
                route: None,
            },
        )
        .unwrap();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    set_gateway(&session, gateway(&gateway_id, true, true));
    let send = routed(
        input(
            &draft_id.to_string(),
            &conversation.to_string(),
            "",
            &[],
            &draft.revision.to_string(),
        ),
        &gateway_id,
        "sim-1",
    );
    assert!(session.send_draft(&send).unwrap().accepted);
    assert_eq!(
        session
            .client
            .messages(conversation)
            .unwrap()
            .last()
            .unwrap()
            .payload
            .recipients,
        before.recipients
    );
}

#[test]
fn retry_clears_only_recorded_failure_and_preserves_outbox_and_attempt() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let path = f.dir.path().join("retry.png");
    std::fs::write(&path, sample_png(8, 8)).unwrap();
    let attachment = session.prepare_attachment(&path).unwrap();
    let attachment_id = attachment.id.parse().unwrap();
    session
        .transfer_errors
        .lock()
        .unwrap()
        .insert(attachment_id, "failed".into());

    let gateway_id = f.binding.device_id.clone();
    set_gateway(&session, gateway(&gateway_id, true, false));
    let draft = session
        .save_draft(&input("draft-new", "", "attempt", &["+15555550101"], "0"))
        .unwrap();
    session
        .send_draft(&routed(
            input(&draft.id, "", "", &[], &draft.revision),
            &gateway_id,
            "sim-1",
        ))
        .unwrap();
    let outbox_before = session.client.pending_outbox_batch(100).unwrap();
    let commands_before = session.client.pending_commands().unwrap();
    let messages_before = session
        .client
        .messages(draft.conversation_id.parse().unwrap())
        .unwrap();

    session.retry_attachment(&attachment.id).unwrap();
    assert!(!session
        .transfer_errors
        .lock()
        .unwrap()
        .contains_key(&attachment_id));
    assert_eq!(
        session.client.pending_outbox_batch(100).unwrap(),
        outbox_before
    );
    assert_eq!(
        session
            .client
            .messages(draft.conversation_id.parse().unwrap())
            .unwrap(),
        messages_before
    );
    assert_eq!(session.client.pending_commands().unwrap(), commands_before);
    assert!(session
        .retry_attachment(&uuid::Uuid::new_v4().to_string())
        .is_err());
    assert_eq!(
        session.retry_attachment(&attachment.id).unwrap_err().code,
        "attachment-not-retryable"
    );
}

#[test]
fn attachment_scope_accepts_own_conversation_and_rejects_foreign_conversation() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let first_path = f.dir.path().join("first.png");
    let second_path = f.dir.path().join("second.png");
    std::fs::write(&first_path, sample_png(8, 8)).unwrap();
    std::fs::write(&second_path, sample_png(9, 9)).unwrap();
    let first = session.prepare_attachment(&first_path).unwrap();
    let second = session.prepare_attachment(&second_path).unwrap();
    let first_conversation = completed_mms(
        &session,
        "scope-first",
        "scope-thread-first",
        Direction::Incoming,
        Some("+15555550101"),
        &[],
        vec![first.id.parse().unwrap()],
    );
    let second_conversation = completed_mms(
        &session,
        "scope-second",
        "scope-thread-second",
        Direction::Incoming,
        Some("+15555550102"),
        &[],
        vec![second.id.parse().unwrap()],
    );
    assert!(session
        .attachment_in_conversation(&first.id, first_conversation)
        .unwrap());
    assert!(!session
        .attachment_in_conversation(&first.id, second_conversation)
        .unwrap());
}

#[test]
fn attachment_scope_excludes_thumbnail_only_references() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let original_path = f.dir.path().join("scope-original.png");
    let thumbnail_path = f.dir.path().join("scope-thumbnail.png");
    std::fs::write(&original_path, sample_png(2, 2)).unwrap();
    std::fs::write(&thumbnail_path, sample_png(1, 1)).unwrap();
    let original = session.prepare_attachment(&original_path).unwrap();
    let thumbnail = session.prepare_attachment(&thumbnail_path).unwrap();
    let acquisition = session
        .client
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "desktop-native-test".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: "scope-thumbnail".into(),
                provider_thread_id: Some("scope-thumbnail-thread".into()),
            },
            direction: Direction::Incoming,
            sender_address: Some("+12025550123".into()),
            recipients: vec![],
            subject: None,
            body: "thumbnail scope".into(),
            imported: false,
            observed_at_ms: 1,
            provider_read: None,
            transaction_id: None,
        })
        .unwrap();
    let original_id = original.id.parse().unwrap();
    let thumbnail_id = thumbnail.id.parse().unwrap();
    session
        .client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "original", original_id)
        .unwrap();
    session
        .client
        .set_mms_acquisition_part_metadata(
            &acquisition.acquisition_id,
            "original",
            Some(2),
            Some(2),
            None,
            Some(thumbnail_id),
        )
        .unwrap();
    session
        .client
        .mark_attachment_uploaded(thumbnail_id, &uuid::Uuid::new_v4().to_string())
        .unwrap();
    let conversation = session
        .client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap()
        .conversation_id;
    assert!(session
        .attachment_in_conversation(&original.id, conversation)
        .unwrap());
    assert!(!session
        .attachment_in_conversation(&thumbnail.id, conversation)
        .unwrap());
}

#[test]
fn legacy_gateway_cache_without_mms_version_is_normalized_to_mms_denied() {
    let f = fixture();
    let data_dir = f.binding.data_dir(f.dir.path());
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(
        data_dir.join(crate::session::GATEWAYS_FILE),
        serde_json::to_vec(&serde_json::json!([{
            "id": uuid::Uuid::new_v4().to_string(),
            "name": "Legacy gateway",
            "simId": "sim-1",
            "online": false,
            "simulated": false,
            "supportsSms": true,
            "supportsMms": true
        }]))
        .unwrap(),
    )
    .unwrap();
    let session = open(&f, &f.binding, &[]);
    let (gateways, known) = session.gateways();
    assert!(known);
    assert!(gateways[0].supports_sms);
    assert!(!gateways[0].supports_mms);
    assert_eq!(gateways[0].mms_content_version, None);
}

#[test]
fn drafts_send_atomically_through_checked_routes_and_map_to_sanitized_dtos() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    session
        .client
        .unlock(&f.profile, &f.header, PHRASE)
        .unwrap();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    let before = session.client.pending_outbox().unwrap();

    // New-conversation draft from the UI placeholder; recipients normalized; extra fields ignored.
    let draft = session
        .save_draft(&input(
            "draft-new",
            "",
            "hello",
            &["+1 (555) 555-0100"],
            "0",
        ))
        .unwrap();
    assert_eq!(draft.revision, "0");
    assert_eq!(draft.recipient_ids, vec!["+15555550100".to_string()]);
    assert!(session
        .save_draft(&input(
            &draft.id,
            &draft.conversation_id,
            "x",
            &["not a phone"],
            "0"
        ))
        .is_err());
    assert_eq!(
        session
            .save_draft(&input(&draft.id, &draft.conversation_id, "stale", &[], "1"))
            .unwrap_err()
            .code,
        "stale-draft"
    );

    // Gateway capabilities not loaded yet: refused, draft untouched.
    let send = routed(
        input(&draft.id, &draft.conversation_id, "", &[], "0"),
        &gateway_id,
        "sim-1",
    );
    assert_eq!(
        session.send_draft(&send).unwrap_err().code,
        "gateways-unknown"
    );
    session.set_status(|s| {
        s.gateways = vec![gateway(&gateway_id, true, false)];
        s.gateways_known = true;
    });
    // Unreported route and stale revision are refused without queueing anything.
    assert_eq!(
        session
            .send_draft(&routed(
                input(&draft.id, "", "", &[], "0"),
                &gateway_id,
                "sim-9"
            ))
            .unwrap_err()
            .code,
        "gateway-unavailable"
    );
    assert_eq!(
        session
            .send_draft(&routed(
                input(&draft.id, "", "", &[], "1"),
                &gateway_id,
                "sim-1"
            ))
            .unwrap_err()
            .code,
        "stale-draft"
    );
    assert!(queued_since(&session.client, &before).is_empty());

    // Accepted == durably queued locally; the route was persisted with CAS before the send.
    let result = session.send_draft(&send).unwrap();
    assert!(result.accepted);
    assert_eq!(result.status, "queued-local");
    assert_eq!(queued_since(&session.client, &before).len(), 1);
    // Double submit of the same revision cannot queue a second command.
    assert_eq!(session.send_draft(&send).unwrap_err().code, "stale-draft");
    assert_eq!(queued_since(&session.client, &before).len(), 1);

    let (snapshot, _) = session
        .snapshot(
            Some(&draft.conversation_id),
            None,
            crate::head(),
            Some("http://127.0.0.1:9".into()),
            crate::notifications::NotificationPreferences::default(),
        )
        .unwrap();
    let conversation = snapshot
        .conversations
        .iter()
        .find(|c| c.id == draft.conversation_id)
        .unwrap();
    assert_eq!(conversation.name, "+15555550100");
    let message = conversation.messages.last().unwrap();
    assert_eq!(
        (message.body.as_str(), message.sender, message.status),
        (
            "hello",
            peppy_desktop_api::MessageSender::SelfSent,
            Some(peppy_desktop_api::MessageStatus::QueuedLocal)
        )
    );
    assert!(
        message.timestamp.is_empty(),
        "no fabricated wall-clock time"
    );
    let stored = snapshot.draft.as_ref().unwrap();
    assert_eq!(stored.text, "");
    assert_eq!(stored.gateway_id.as_deref(), Some(gateway_id.as_str()));
    assert_eq!(stored.sim_id.as_deref(), Some("sim-1"));
    assert_eq!(snapshot.encryption.state, "unlocked");
    // The send plus this device's capability record, which is queued at unlock (ADR A4).
    assert_eq!(snapshot.pending_count, 2);
    assert_sanitized(&serde_json::to_string(&snapshot).unwrap(), f.dir.path());

    // MMS: attachments need an MMS-capable route; previews are native re-encoded data URLs.
    let png = f.dir.path().join("photo.png");
    std::fs::write(&png, sample_png(64, 48)).unwrap();
    let attachment = session.prepare_attachment(&png).unwrap();
    assert_eq!(attachment.media_type, "image/png");
    assert!(attachment
        .preview_url
        .as_deref()
        .unwrap()
        .starts_with("data:image/png;base64,"));
    let mut with_media = input(
        &stored.id,
        &stored.conversation_id,
        "",
        &[],
        &stored.revision,
    );
    with_media.attachment_ids = vec![attachment.id.clone()];
    let saved = session.save_draft(&with_media).unwrap();
    assert_eq!(
        saved.gateway_id.as_deref(),
        Some(gateway_id.as_str()),
        "route survives saves that omit it"
    );
    let send_mms = routed(
        input(&saved.id, "", "", &[], &saved.revision),
        &gateway_id,
        "sim-1",
    );
    assert_eq!(
        session.send_draft(&send_mms).unwrap_err().code,
        "mms-unsupported"
    );
    session.set_status(|s| s.gateways = vec![gateway(&gateway_id, true, true)]);
    assert!(session.send_draft(&send_mms).unwrap().accepted);
    assert_eq!(
        session.client.pending_uploads().unwrap().len(),
        1,
        "media upload is pending before the MMS can seal"
    );
    let (snapshot, _) = session
        .snapshot(
            Some(&draft.conversation_id),
            None,
            crate::head(),
            None,
            crate::notifications::NotificationPreferences::default(),
        )
        .unwrap();
    let message = snapshot
        .conversations
        .iter()
        .find(|c| c.id == draft.conversation_id)
        .unwrap()
        .messages
        .last()
        .unwrap()
        .attachments
        .clone();
    assert_eq!(message.len(), 1);
    assert_eq!(
        message[0].state,
        peppy_desktop_api::AttachmentStateDto::Uploading
    );
    assert!(message[0]
        .preview_url
        .as_deref()
        .unwrap()
        .starts_with("data:image/png;base64,"));
    assert_sanitized(&serde_json::to_string(&snapshot).unwrap(), f.dir.path());

    assert_eq!(
        session.mark_seen(&["nope".into()]).unwrap_err().code,
        "invalid-message"
    );
}

#[test]
fn clearing_saved_draft_recipients_persists_and_new_draft_cannot_send() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let before = session.client.pending_outbox().unwrap();
    let draft = session
        .save_draft(&input("draft-new", "", "attempt", &["+15555550100"], "0"))
        .unwrap();

    let cleared = session
        .save_draft(&input(
            &draft.id,
            &draft.conversation_id,
            "attempt",
            &[],
            &draft.revision,
        ))
        .unwrap();
    assert!(cleared.recipient_ids.is_empty());
    let (snapshot, _) = session
        .snapshot(
            Some(&draft.conversation_id),
            None,
            crate::head(),
            None,
            crate::notifications::NotificationPreferences::default(),
        )
        .unwrap();
    assert!(snapshot.draft.unwrap().recipient_ids.is_empty());

    let gateway_id = uuid::Uuid::new_v4().to_string();
    set_gateway(&session, gateway(&gateway_id, true, false));
    assert_eq!(
        session
            .send_draft(&routed(
                input(
                    &cleared.id,
                    &cleared.conversation_id,
                    "",
                    &[],
                    &cleared.revision,
                ),
                &gateway_id,
                "sim-1",
            ))
            .unwrap_err()
            .code,
        "invalid-recipient"
    );
    assert!(queued_since(&session.client, &before).is_empty());
}

#[test]
fn mark_seen_scoped_validates_the_whole_batch_before_mutation() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let first = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550101".into(),
            body: "first".into(),
            provider_message_id: Some("seen-first".into()),
            imported: false,
        })
        .unwrap();
    let second = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550102".into(),
            body: "second".into(),
            provider_message_id: Some("seen-second".into()),
            imported: false,
        })
        .unwrap();
    let first_id = session.client.messages(first.conversation_id).unwrap()[0]
        .payload
        .record
        .message_id
        .to_string();
    let second_id = session.client.messages(second.conversation_id).unwrap()[0]
        .payload
        .record
        .message_id
        .to_string();

    let error = session
        .mark_seen_scoped(&[first_id, second_id], Some(first.conversation_id))
        .unwrap_err();
    assert_eq!(error.code, "window-context");
    let first_summary = session
        .client
        .list_conversations()
        .unwrap()
        .into_iter()
        .find(|item| item.conversation_id == first.conversation_id)
        .unwrap();
    assert_eq!(
        first_summary.unread_count, 1,
        "validation failure is atomic"
    );
}

#[test]
fn mark_seen_rejects_oversized_batches_before_parsing() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let ids = vec!["not-an-id".to_owned(); 1001];
    assert_eq!(
        session.mark_seen(&ids).unwrap_err().message,
        "Too many message IDs in one request."
    );
}

#[test]
fn snapshot_pending_count_is_exact_beyond_the_old_batch_cap() {
    // Cross the old 200-row pending count cap.
    const QUEUED: usize = 201;
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let received = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550100".into(),
            body: "pending count target".into(),
            provider_message_id: Some("pending-count-target".into()),
            imported: false,
        })
        .unwrap();
    let route = GatewayRoute::Carrier {
        gateway_device_id: DeviceId::new(),
        subscription_id: "sim-1".into(),
    };
    let baseline = session.client.pending_outbox_count().unwrap();
    for sequence in 0..QUEUED {
        session
            .client
            .queue_send(
                OutgoingSms {
                    conversation_id: received.conversation_id,
                    recipients: vec!["+15555550100".into()],
                    body: format!("queued-{sequence}"),
                },
                route.clone(),
            )
            .unwrap();
    }
    let (snapshot, _) = session
        .snapshot(
            Some(&received.conversation_id.to_string()),
            None,
            crate::head(),
            None,
            crate::notifications::NotificationPreferences::default(),
        )
        .unwrap();
    assert!(baseline + QUEUED > 200);
    assert_eq!(snapshot.pending_count, (baseline + QUEUED) as u64);
}

#[test]
fn saved_empty_recipients_reply_uses_established_conversation_at_send_time() {
    let f = fixture();
    let session = open(&f, &f.binding, &[]);
    unlock(&session, &f);
    let received = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550101".into(),
            body: "existing message".into(),
            provider_message_id: Some("established-reply".into()),
            imported: false,
        })
        .unwrap();
    assert!(!received.duplicate);

    let draft = session
        .save_draft(&input(
            "draft-new",
            &received.conversation_id.to_string(),
            "reply",
            &[],
            "0",
        ))
        .unwrap();
    assert!(draft.recipient_ids.is_empty());

    let gateway_id = uuid::Uuid::new_v4().to_string();
    set_gateway(&session, gateway(&gateway_id, true, false));
    let outbox_before = session.client.pending_outbox_batch(10).unwrap().len();
    assert!(
        session
            .send_draft(&routed(
                input(&draft.id, &draft.conversation_id, "", &[], &draft.revision),
                &gateway_id,
                "sim-1",
            ))
            .unwrap()
            .accepted
    );
    assert_eq!(
        session.client.pending_outbox_batch(10).unwrap().len(),
        outbox_before + 1
    );
    assert_eq!(
        session
            .client
            .messages(received.conversation_id)
            .unwrap()
            .last()
            .unwrap()
            .payload
            .recipients,
        vec!["+15555550101"]
    );
}

#[test]
fn reopen_preserves_key_and_cached_unlock_and_bindings_never_share_clients() {
    let f = fixture();
    let first_key = {
        let session = open(&f, &f.binding, &[]);
        session
            .client
            .unlock(&f.profile, &f.header, PHRASE)
            .unwrap();
        session
            .save_draft(&input("draft-new", "", "kept", &["+15555550100"], "0"))
            .unwrap();
        session.persist_gateways(&[gateway(&uuid::Uuid::new_v4().to_string(), true, false)]);
        let cache = session.client.export_native_key_cache(1).unwrap();
        f.store
            .set(
                &f.binding.key_cache_account(1),
                cache.native_storage_bytes(),
            )
            .unwrap();
        f.store
            .get(&f.binding.db_key_account())
            .unwrap()
            .unwrap()
            .to_vec()
    };
    // Reimport/reopen: the existing key is preserved and the database opens with its data;
    // the native key cache restores the unlocked state without a passphrase.
    assert_eq!(
        ensure_database_key(&f.store, &f.binding, &f.binding.database_path(f.dir.path()))
            .unwrap()
            .as_slice(),
        first_key.as_slice()
    );
    let reopened = open(&f, &f.binding, &[1]);
    assert_eq!(reopened.client.compose_drafts().unwrap()[0].text, "kept");
    let keys = reopened.client.key_status().unwrap();
    assert!(keys.active_epoch == Some(1) && keys.unlocked_epochs.contains(&1));
    let (gateways, known) = reopened.gateways();
    assert!(
        known && gateways.len() == 1,
        "last reported routes survive restart for offline sends"
    );
    drop(reopened);

    // Another device of the same vault: separate key, database and client; no shared state.
    let other_device = uuid::Uuid::new_v4().to_string();
    let other = parse_credential(&credential_json(
        "http://127.0.0.1:9",
        &f.binding.vault_id,
        &other_device,
        TOKEN,
    ))
    .unwrap();
    store_credential(&f.store, &other).unwrap();
    let second = open(&f, &other.binding(), &[1]);
    assert!(second.client.compose_drafts().unwrap().is_empty());
    assert_ne!(
        f.store
            .get(&other.binding().db_key_account())
            .unwrap()
            .unwrap()
            .to_vec(),
        first_key
    );
    assert_eq!(
        second.client.key_status().unwrap().active_epoch,
        None,
        "another device's cache is never applied"
    );
    drop(second);

    // A wrong stored key is reported, never treated as a new database; nothing is reset.
    f.store
        .set(&f.binding.db_key_account(), &[7u8; 32])
        .unwrap();
    let error = open_session(f.dir.path(), &f.store, &f.binding, &[], noop())
        .err()
        .unwrap();
    assert_eq!(error.code, "database-key-mismatch");
    f.store
        .set(&f.binding.db_key_account(), &first_key)
        .unwrap();
    assert_eq!(
        open(&f, &f.binding, &[]).client.compose_drafts().unwrap()[0].text,
        "kept"
    );
}

#[test]
fn missing_credential_or_origin_mismatch_fails_closed() {
    let f = fixture();
    let mut moved = f.binding.clone();
    moved.origin = "https://elsewhere.test".into();
    assert_eq!(
        open_session(f.dir.path(), &f.store, &moved, &[], noop())
            .err()
            .unwrap()
            .code,
        "origin-binding"
    );
    let mut unknown = f.binding.clone();
    unknown.device_id = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        open_session(f.dir.path(), &f.store, &unknown, &[], noop())
            .err()
            .unwrap()
            .code,
        "credentials-required"
    );
}

/// Real server router + PostgreSQL over TCP, real HTTP and WebSocket from the native supervisor.
#[cfg(test)]
mod real_server {
    use super::*;
    use crate::{session::VaultSummary, sync, AppState};
    use peppy_client_core::{
        Client, ClientConfig, Cursor, DatabaseKey, DeviceId, IncomingSms, PermitDecision,
        SendResult, VaultId,
    };
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use sqlx::postgres::PgPoolOptions;
    use std::{str::FromStr, time::Duration};

    const ADDRESS: &str = "+15555550123";

    /// Authorization header of every replay request (`GET /v1/events`) the test server answered.
    type EventReads = Arc<std::sync::Mutex<Vec<String>>>;

    /// Counts replay requests per device without changing the response.
    async fn record_event_reads(
        axum::extract::State(reads): axum::extract::State<EventReads>,
        request: axum::extract::Request,
        next: axum::middleware::Next,
    ) -> axum::response::Response {
        if request.method() == axum::http::Method::GET && request.uri().path() == "/v1/events" {
            let header = request
                .headers()
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            reads.lock().unwrap().push(header);
        }
        next.run(request).await
    }

    struct Server {
        url: String,
        owner: String,
        vault: VaultId,
        profile: KeyProfile,
        header: VaultCheckHeader,
        fingerprint: String,
        pool: sqlx::PgPool,
        schema: TestSchema,
        task: tokio::task::JoinHandle<()>,
        _task_guard: AbortOnDrop,
        event_reads: EventReads,
    }

    struct TestSchema {
        database_url: String,
        name: String,
        active: bool,
    }

    impl Drop for TestSchema {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let database_url = self.database_url.clone();
            let name = self.name.clone();
            let (sender, receiver) = std::sync::mpsc::sync_channel(1);
            let worker = std::thread::Builder::new().spawn(move || {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map(|runtime| {
                        runtime.block_on(async {
                            tokio::time::timeout(Duration::from_secs(5), async {
                                let pool = PgPoolOptions::new()
                                    .max_connections(1)
                                    .connect(&database_url)
                                    .await?;
                                sqlx::query(sqlx::AssertSqlSafe(format!(
                                    "DROP SCHEMA IF EXISTS {name} CASCADE"
                                )))
                                .execute(&pool)
                                .await?;
                                Ok::<_, sqlx::Error>(())
                            })
                            .await
                        })
                    });
                let _ = sender.send(result);
            });
            if worker.is_err()
                || !matches!(
                    receiver.recv_timeout(Duration::from_secs(6)),
                    Ok(Ok(Ok(Ok(()))))
                )
            {
                eprintln!("failed to clean up test schema {}", self.name);
            }
        }
    }

    async fn start() -> Server {
        let database_url = std::env::var("TEST_DATABASE_URL").expect(
            "TEST_DATABASE_URL required; source .opencode/sessions/messaging-foundation/test.env",
        );
        let admin = PgPoolOptions::new()
            .max_connections(2)
            .connect(&database_url)
            .await
            .unwrap();
        let schema = format!("peppy_desktop_test_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
            .execute(&admin)
            .await
            .unwrap();
        let schema = TestSchema {
            database_url: database_url.clone(),
            name: schema,
            active: true,
        };
        let mut isolated: url::Url = database_url.parse().unwrap();
        isolated
            .query_pairs_mut()
            .append_pair("options", &format!("-csearch_path={}", schema.name));
        let pool = PgPoolOptions::new()
            .max_connections(5)
            .connect(isolated.as_str())
            .await
            .unwrap();
        sqlx::migrate!("../../../services/server/migrations")
            .run(&pool)
            .await
            .unwrap();
        let mut config = peppy_server::config::Config::from_env()
            .expect("complete S3 test configuration is required");
        config.database_url = isolated.to_string();
        let mut server = peppy_server::ServerBuilder::community(config, pool.clone())
            .build()
            .await
            .unwrap();
        server.start_maintenance().unwrap();
        let event_reads = EventReads::default();
        let router = server.router().layer(axum::middleware::from_fn_with_state(
            event_reads.clone(),
            record_event_reads,
        ));
        let vault = VaultId::new();
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let fingerprint = profile.fingerprint().unwrap();
        let root = derive_root_key(PHRASE, &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let owner = peppy_server::api::create_owner(
            &pool,
            serde_json::to_value(&profile).unwrap(),
            serde_json::to_vec(&header).unwrap(),
            fingerprint.clone(),
            1,
        )
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let task_guard = AbortOnDrop(task.abort_handle());
        Server {
            url: format!("http://{address}"),
            owner: owner.device_token,
            vault,
            profile,
            header,
            fingerprint,
            pool,
            schema,
            task,
            _task_guard: task_guard,
            event_reads,
        }
    }

    impl Server {
        async fn add_test_device(&self, role: &str) -> (DeviceId, String) {
            let id = DeviceId::new();
            let token = format!(
                "{:032x}{:032x}{:032x}",
                uuid::Uuid::new_v4().as_u128(),
                uuid::Uuid::new_v4().as_u128(),
                uuid::Uuid::new_v4().as_u128()
            );
            let mut transaction = self.pool.begin().await.unwrap();
            sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(self.vault.0)
                .bind(id.0)
                .bind(role)
                .bind(json!({}))
                .bind(&self.fingerprint)
                .bind(1_i32)
                .execute(&mut *transaction)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO device_credentials(token_digest,vault_id,device_id) VALUES($1,$2,$3)",
            )
            .bind(Sha256::digest(token.as_bytes()).as_slice())
            .bind(self.vault.0)
            .bind(id.0)
            .execute(&mut *transaction)
            .await
            .unwrap();
            transaction.commit().await.unwrap();
            (id, token)
        }
        /// Replay requests (`GET /v1/events`) answered for the device that holds `token`.
        fn replay_requests(&self, token: &str) -> usize {
            let bearer = format!("Bearer {token}");
            self.event_reads
                .lock()
                .unwrap()
                .iter()
                .filter(|header| **header == bearer)
                .count()
        }
        async fn shutdown(mut self) {
            self.task.abort();
            let _ = self.task.await;
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DROP SCHEMA IF EXISTS {} CASCADE",
                self.schema.name
            )))
            .execute(&self.pool)
            .await
            .unwrap();
            self.schema.active = false;
        }
    }

    /// Minimal gateway peer using only public client-core APIs and the server's HTTP routes.
    struct Gateway {
        client: Client,
        token: String,
        url: String,
        _dir: tempfile::TempDir,
    }
    impl Gateway {
        /// Uploads queued records without pulling, so this peer stays behind the server.
        async fn upload_outbox(&self) {
            let http = reqwest::Client::new();
            for envelope in self.client.pending_outbox().unwrap() {
                http.post(format!("{}/v1/events", self.url))
                    .bearer_auth(&self.token)
                    .json(&envelope)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
                self.client.ack_outbox(envelope.envelope_id).unwrap();
            }
        }
        async fn sync(&self) {
            self.upload_outbox().await;
            let http = reqwest::Client::new();
            let after = self.client.receive_cursor().unwrap().0;
            let page: Value = http
                .get(format!("{}/v1/events?after={after}&limit=100", self.url))
                .bearer_auth(&self.token)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            for event in page["events"].as_array().unwrap() {
                let cursor: u64 = event["cursor"].as_str().unwrap().parse().unwrap();
                self.client
                    .ingest_raw(event["envelope"].to_string().as_bytes(), Cursor(cursor))
                    .unwrap();
            }
            self.client
                .observe_replay_head(Cursor(
                    page["high_water_cursor"].as_str().unwrap().parse().unwrap(),
                ))
                .unwrap();
            while self.client.apply_pending(1000).unwrap().applied > 0 {}
        }
    }

    async fn until(what: &str, seconds: u64, mut check: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
        while !check() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires TEST_DATABASE_URL and S3; see notes"]
    async fn real_server_contact_book_paging_search_and_delete_for_all_devices() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let server = start().await;
        let (phone_id, phone_token) = server.add_test_device("gateway").await;
        let (laptop_id, laptop_token) = server.add_test_device("device").await;
        let (receiver_id, receiver_token) = server.add_test_device("device").await;
        let make_peer = |id, token| {
            let dir = tempfile::tempdir().unwrap();
            let client = Client::open(
                ClientConfig {
                    database_path: dir.path().join("client.db"),
                    vault_id: server.vault,
                    device_id: id,
                },
                DatabaseKey::new(&[5; 32]).unwrap(),
            )
            .unwrap();
            client
                .unlock(&server.profile, &server.header, PHRASE)
                .unwrap();
            Gateway {
                client,
                token,
                url: server.url.clone(),
                _dir: dir,
            }
        };
        let phone = make_peer(phone_id, phone_token);
        let receiver = make_peer(receiver_id, receiver_token);
        for peer in [&phone, &receiver] {
            let snapshot: Value = reqwest::Client::new()
                .get(format!("{}/v1/snapshot", server.url))
                .bearer_auth(&peer.token)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            peer.client
                .set_server_compaction_state(
                    snapshot["compaction_supported"].as_bool().unwrap(),
                    snapshot["compaction_active"].as_bool().unwrap(),
                )
                .unwrap();
        }
        let book_id = "real-server-contact-book";
        let contacts: Vec<Value> = (0..450)
            .map(|n| json!({
                "id": format!("contact-{n:03}"), "book_id": book_id, "revision": "1",
                "display_name": format!("Person {n:03}"),
                "name": {"given": format!("Person {n:03}"), "family": "Example"},
                "phones": [{"id": "phone", "value": format!("+1555000{n:04}")}],
                "emails": if n == 1 { json!([{"id":"email","value":"person@example.test"}]) } else { json!([]) },
                "organization": if n == 2 { "Example Organization" } else { "" },
                "addresses": [], "provenance": {"source_id": format!("source-{n:03}"), "read_only": false}
            }))
            .collect();
        phone.client.capture_contact_book(&json!({
            "schema_version": 1,
            "book": {"id": book_id, "owner_device_id": phone_id.to_string(), "generation": "1", "state": "active", "region": "US"},
            "contacts": contacts
        }).to_string()).unwrap();
        while phone.client.seal_pending_batch(1000).unwrap() > 0 {}
        phone.sync().await;

        for _ in 0..5 {
            receiver.sync().await;
        }
        let (_root, state, laptop) = desktop(&server, laptop_id, &laptop_token).await;
        until("all contact rows on laptop", 60, || {
            crate::contacts::list_books(&laptop)
                .ok()
                .is_some_and(|books| {
                    books
                        .iter()
                        .any(|book| book["id"] == book_id && book["contactCount"] == 450)
                })
        })
        .await;
        let receiver_books: Value =
            serde_json::from_str(&receiver.client.list_contact_books_json().unwrap()).unwrap();
        assert_eq!(receiver_books["books"][0]["contact_count"], 450);

        let mut ids = Vec::new();
        let mut request = json!({});
        for expected in [200, 200, 50] {
            let page = crate::contacts::list_contacts_page(&laptop, book_id, &request).unwrap();
            assert_eq!(page["total"], 450);
            let rows = page["contacts"].as_array().unwrap();
            assert_eq!(rows.len(), expected);
            ids.extend(
                rows.iter()
                    .map(|row| row["id"].as_str().unwrap().to_owned()),
            );
            request = json!({"cursor": page["nextCursor"]});
        }
        assert!(request["cursor"].is_null());
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            450
        );
        let through =
            crate::contacts::list_contacts_page(&laptop, book_id, &json!({"through": ids[299]}))
                .unwrap();
        assert_eq!(through["throughFound"], true);
        assert_eq!(through["contacts"].as_array().unwrap().len(), 300);
        let search = laptop
            .client
            .search_local(peppy_client_core::LocalSearchRequest {
                query: "Person 123".into(),
                kind: Some(peppy_client_core::SearchKind::Contact),
                cursor: None,
                limit: None,
            })
            .unwrap();
        let search =
            serde_json::to_value(crate::contacts::search_page_view(&laptop, search).unwrap())
                .unwrap();
        let hit = &search["items"][0];
        assert_eq!(hit["kind"], "contact");
        assert!(!hit["phones"].as_array().unwrap().is_empty());
        for field in ["title", "subtitle", "bookLabel"] {
            assert_ne!(hit[field].as_str(), Some(book_id));
        }

        reqwest::Client::new()
            .post(format!("{}/v1/devices/{}/revoke", server.url, phone_id.0))
            .bearer_auth(&server.owner)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        until("revoked phone roster", 60, || {
            laptop.revoked_devices().contains(&phone_id.to_string())
        })
        .await;
        until("laptop current", 60, || {
            laptop.sync_current().unwrap_or(false)
        })
        .await;
        assert_eq!(
            laptop.client.delete_contact_book(&json!({"book_id": book_id, "revoked_device_ids": [phone_id.to_string()], "sync_current": false}).to_string()),
            Err(peppy_client_core::Error::InvalidRequest("contact book deletion needs an up-to-date sync"))
        );
        let deleted = crate::contacts::delete_book(&laptop, book_id).unwrap();
        assert_eq!(deleted["contacts"], 450);
        until("laptop delete uploaded", 60, || {
            laptop.client.pending_outbox().unwrap().is_empty()
        })
        .await;
        assert!(crate::contacts::list_books(&laptop)
            .unwrap()
            .iter()
            .all(|book| book["id"] != book_id));
        for _ in 0..10 {
            receiver.sync().await;
        }
        let books: Value =
            serde_json::from_str(&receiver.client.list_contact_books_json().unwrap()).unwrap();
        assert!(books["books"]
            .as_array()
            .unwrap()
            .iter()
            .all(|book| book["id"] != book_id));
        while receiver.client.seal_pending_batch(1000).unwrap() > 0 {}
        // The deleter covered every contact held by this receiver; it must not enqueue duplicates.
        assert!(receiver.client.pending_outbox().unwrap().is_empty());
        let (fresh_id, fresh_token) = server.add_test_device("device").await;
        let fresh = make_peer(fresh_id, fresh_token);
        let snapshot: Value = reqwest::Client::new()
            .get(format!("{}/v1/snapshot", server.url))
            .bearer_auth(&fresh.token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        fresh
            .client
            .set_server_compaction_state(
                snapshot["compaction_supported"].as_bool().unwrap(),
                snapshot["compaction_active"].as_bool().unwrap(),
            )
            .unwrap();
        for _ in 0..10 {
            fresh.sync().await;
        }
        let books: Value =
            serde_json::from_str(&fresh.client.list_contact_books_json().unwrap()).unwrap();
        assert!(books["books"]
            .as_array()
            .unwrap()
            .iter()
            .all(|book| book["id"] != book_id));
        let search = fresh
            .client
            .search_local(peppy_client_core::LocalSearchRequest {
                query: "Person".into(),
                kind: Some(peppy_client_core::SearchKind::Contact),
                cursor: None,
                limit: None,
            })
            .unwrap();
        assert!(search.items.is_empty());
        state.close_session().await;
        server.shutdown().await;
    }

    /// Gateway peer for the deletion scenario: its compaction state comes from the real snapshot route.
    async fn gateway_peer(server: &Server, id: DeviceId, token: String) -> Gateway {
        let dir = tempfile::tempdir().unwrap();
        let client = Client::open(
            ClientConfig {
                database_path: dir.path().join("client.db"),
                vault_id: server.vault,
                device_id: id,
            },
            DatabaseKey::new(&[5; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(&server.profile, &server.header, PHRASE)
            .unwrap();
        let snapshot: Value = reqwest::Client::new()
            .get(format!("{}/v1/snapshot", server.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        client
            .set_server_compaction_state(
                snapshot["compaction_supported"].as_bool().unwrap(),
                snapshot["compaction_active"].as_bool().unwrap(),
            )
            .unwrap();
        Gateway {
            client,
            token,
            url: server.url.clone(),
            _dir: dir,
        }
    }

    /// Every envelope the server still stores for this vault, read as `token`, with its cursor.
    async fn stored(url: &str, token: &str) -> Vec<(u64, Value)> {
        let http = reqwest::Client::new();
        let mut after = 0_u64;
        let mut out = Vec::new();
        loop {
            let page: Value = http
                .get(format!("{url}/v1/events?after={after}&limit=100"))
                .bearer_auth(token)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            let events = page["events"].as_array().unwrap();
            if events.is_empty() {
                return out;
            }
            for event in events {
                after = event["cursor"].as_str().unwrap().parse().unwrap();
                out.push((after, event["envelope"].clone()));
            }
        }
    }

    /// Polls the stored envelopes until `ready` accepts them, failing after `seconds`.
    async fn poll_stored(
        url: &str,
        token: &str,
        what: &str,
        seconds: u64,
        ready: impl Fn(&[(u64, Value)]) -> bool,
    ) -> Vec<(u64, Value)> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
        loop {
            let envelopes = stored(url, token).await;
            if ready(&envelopes) {
                return envelopes;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// `(compaction key, terminal)` for each compaction-bearing envelope `device` produced.
    fn compaction_records(envelopes: &[(u64, Value)], device: DeviceId) -> Vec<(String, bool)> {
        let device = device.to_string();
        envelopes
            .iter()
            .filter(|(_, envelope)| {
                envelope["producer_device_id"].as_str() == Some(device.as_str())
            })
            .filter_map(|(_, envelope)| {
                let compaction = envelope.get("compaction")?;
                Some((
                    compaction["key"].as_str()?.to_owned(),
                    compaction["terminal"].as_bool() == Some(true),
                ))
            })
            .collect()
    }

    /// The contact count a gateway peer reports for `book_id`, when the book is listed.
    fn peer_contact_count(client: &Client, book_id: &str) -> Option<u64> {
        let books: Value = serde_json::from_str(&client.list_contact_books_json().ok()?).ok()?;
        let book = books["books"]
            .as_array()?
            .iter()
            .find(|book| book["id"] == book_id)?;
        book["contact_count"].as_u64()
    }

    /// The contact count the desktop view reports for `book_id`, when the book is listed.
    fn desktop_contact_count(session: &Session, book_id: &str) -> Option<u64> {
        let book = crate::contacts::list_books(session)
            .ok()?
            .into_iter()
            .find(|book| book["id"] == book_id)?;
        book["contactCount"].as_u64()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires TEST_DATABASE_URL plus the local SeaweedFS S3 from test.env; run with --include-ignored"]
    async fn real_server_receiver_finishes_a_deletion_delivered_over_the_socket() {
        receiver_completes_deletion(false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires TEST_DATABASE_URL plus the local SeaweedFS S3 from test.env; run with --include-ignored"]
    async fn real_server_receiver_finishes_after_unlock_when_locked_at_the_fence() {
        receiver_completes_deletion(true).await;
    }

    /// The phone publishes c1..c5, and the deleter learns them. The phone then adds c6, which the
    /// deleter never syncs. The phone is revoked and the deleter deletes the book. The receiver,
    /// either live over its socket or locked until after the fence arrives, must drop the book and
    /// upload exactly one member, for c6.
    async fn receiver_completes_deletion(locked_at_fence: bool) {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let server = start().await;
        let (phone_id, phone_token) = server.add_test_device("gateway").await;
        let (deleter_id, deleter_token) = server.add_test_device("device").await;
        let (receiver_id, receiver_token) = server.add_test_device("device").await;
        let phone = gateway_peer(&server, phone_id, phone_token).await;
        let deleter = gateway_peer(&server, deleter_id, deleter_token.clone()).await;
        let book_id = "receiver-deletion-book";
        let capture = |numbers: std::ops::Range<usize>| {
            json!({
                "schema_version": 1,
                "book": {"id": book_id, "owner_device_id": phone_id.to_string(), "generation": "1", "state": "active", "region": "US"},
                "contacts": numbers.map(|n| json!({
                    "id": format!("contact-{n:03}"), "book_id": book_id, "revision": "1",
                    "display_name": format!("Contact {n:03}"),
                    "name": {"given": format!("Contact {n:03}"), "family": "Example"},
                    "phones": [{"id": "phone", "value": format!("+1555000{n:04}")}],
                    "emails": [], "organization": "", "addresses": [],
                    "provenance": {"source_id": format!("source-{n:03}"), "read_only": false}
                })).collect::<Vec<_>>()
            })
            .to_string()
        };

        // The phone publishes c1..c5. The deleter syncs until it holds all five.
        phone.client.capture_contact_book(&capture(1..6)).unwrap();
        while phone.client.seal_pending_batch(1000).unwrap() > 0 {}
        phone.sync().await;
        for _ in 0..5 {
            deleter.sync().await;
            if peer_contact_count(&deleter.client, book_id) == Some(5) {
                break;
            }
        }
        assert_eq!(peer_contact_count(&deleter.client, book_id), Some(5));

        // The receiver is a real desktop session with its own replay worker. Locked, it only
        // ingests; otherwise it unlocks and must reach the current state on the first publication.
        let (_root, state, receiver) = desktop_locked(
            &server,
            receiver_id,
            &receiver_token,
            Arc::new(|| {}),
            |_| {},
        )
        .await;
        if !locked_at_fence {
            unlock_desktop(&state, &receiver).await;
        }
        let head = stored(&server.url, &deleter_token)
            .await
            .last()
            .map_or(0, |(cursor, _)| *cursor);
        until("receiver ingests c1..c5", 60, || {
            receiver.client.receive_cursor().unwrap().0 >= head
        })
        .await;
        if !locked_at_fence {
            until("receiver holds c1..c5, is live and is current", 60, || {
                desktop_contact_count(&receiver, book_id) == Some(5)
                    && receiver.status.lock().unwrap().live
                    && receiver.sync_current().unwrap_or(false)
            })
            .await;
        }

        // The phone adds c6. The deleter does not sync again, so it never learns c6.
        let known: std::collections::HashSet<String> =
            compaction_records(&stored(&server.url, &deleter_token).await, phone_id)
                .into_iter()
                .map(|(key, _)| key)
                .collect();
        let captured: Value =
            serde_json::from_str(&phone.client.capture_contact_book(&capture(1..7)).unwrap())
                .unwrap();
        assert_eq!(captured["changed"], 1, "only c6 is a new contact");
        while phone.client.seal_pending_batch(1000).unwrap() > 0 {}
        phone.sync().await;
        let after_c6 = stored(&server.url, &deleter_token).await;
        let mut added: Vec<String> = compaction_records(&after_c6, phone_id)
            .into_iter()
            .map(|(key, _)| key)
            .filter(|key| !known.contains(key))
            .collect();
        added.sort();
        added.dedup();
        let [contact6] = <[String; 1]>::try_from(added).expect("c6 has one new contact key");
        let head_c6 = after_c6.last().map_or(0, |(cursor, _)| *cursor);
        if locked_at_fence {
            until("locked receiver ingests c6", 60, || {
                receiver.client.receive_cursor().unwrap().0 >= head_c6
            })
            .await;
        } else {
            until("receiver holds c1..c6", 60, || {
                desktop_contact_count(&receiver, book_id) == Some(6)
            })
            .await;
        }

        // The phone is revoked through the owner route, then the deleter deletes the book.
        reqwest::Client::new()
            .post(format!("{}/v1/devices/{}/revoke", server.url, phone_id.0))
            .bearer_auth(&server.owner)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let deleted: Value = serde_json::from_str(
            &deleter
                .client
                .delete_contact_book(
                    &json!({"book_id": book_id, "revoked_device_ids": [phone_id.to_string()], "sync_current": true})
                        .to_string(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(deleted["contacts"], 5);
        deleter.upload_outbox().await;
        let deletion = stored(&server.url, &deleter_token).await;
        let deleter_records = compaction_records(&deletion, deleter_id);
        let members: std::collections::HashSet<String> = deleter_records
            .iter()
            .filter(|(_, terminal)| *terminal)
            .map(|(key, _)| key.clone())
            .collect();
        assert_eq!(members.len(), 5, "one terminal member per deleted contact");
        assert_eq!(deleter_records.len(), 6, "the book fence plus five members");
        assert!(members.is_subset(&known) && !members.contains(&contact6));
        let fence_head = deletion.last().map_or(0, |(cursor, _)| *cursor);
        let replays_at_delete = server.replay_requests(&receiver_token);

        // A locked receiver takes the fence, then gets unlocked with no further deleter traffic.
        if locked_at_fence {
            until("locked receiver ingests the fence", 60, || {
                receiver.client.receive_cursor().unwrap().0 >= fence_head
            })
            .await;
            unlock_desktop(&state, &receiver).await;
        }
        until("receiver drops the deleted book", 60, || {
            crate::contacts::list_books(&receiver)
                .unwrap()
                .iter()
                .all(|book| book["id"] != book_id)
        })
        .await;

        // Exactly one member, for c6, is uploaded; none for c1..c5. A settle window catches late duplicates.
        poll_stored(
            &server.url,
            &deleter_token,
            "the receiver's deletion member",
            60,
            |envelopes| !compaction_records(envelopes, receiver_id).is_empty(),
        )
        .await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        let uploaded = compaction_records(&stored(&server.url, &deleter_token).await, receiver_id);
        assert_eq!(uploaded, vec![(contact6.clone(), true)]);
        assert!(receiver.client.pending_outbox_batch(10).unwrap().is_empty());
        println!(
            "receiver replay requests after the delete: {}",
            server.replay_requests(&receiver_token) - replays_at_delete
        );

        // A fresh device never sees the book, c6, or any contact.
        let (fresh_id, fresh_token) = server.add_test_device("device").await;
        let fresh = gateway_peer(&server, fresh_id, fresh_token).await;
        for _ in 0..10 {
            fresh.sync().await;
        }
        let books: Value =
            serde_json::from_str(&fresh.client.list_contact_books_json().unwrap()).unwrap();
        assert!(books["books"]
            .as_array()
            .unwrap()
            .iter()
            .all(|book| book["id"] != book_id));
        let search = fresh
            .client
            .search_local(peppy_client_core::LocalSearchRequest {
                query: "Contact".into(),
                kind: Some(peppy_client_core::SearchKind::Contact),
                cursor: None,
                limit: None,
            })
            .unwrap();
        assert!(search.items.is_empty());
        state.close_session().await;
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires TEST_DATABASE_URL (local PostgreSQL); run with --include-ignored, see reports/DU-final.md"]
    async fn real_server_import_unlock_ws_send_status_and_incoming() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let server = start().await;
        let (desktop_id, desktop_token) = server.add_test_device("device").await;
        let (gateway_id, gateway_token) = server.add_test_device("gateway").await;
        // The gateway reports one simulated SIM through the capability contract.
        reqwest::Client::new().post(format!("{}/v1/capabilities", server.url)).bearer_auth(&gateway_token)
            .json(&json!({"simulator":true,"capabilities":{"sims":[{"subscription_id":"sim-1","label":"SIM 1","sms":"available","mms":"unsupported"}]}}))
            .send().await.unwrap().error_for_status().unwrap();
        let gateway_dir = tempfile::tempdir().unwrap();
        let gateway = Gateway {
            client: Client::open(
                ClientConfig {
                    database_path: gateway_dir.path().join("gateway.db"),
                    vault_id: server.vault,
                    device_id: gateway_id,
                },
                DatabaseKey::new(&[3; 32]).unwrap(),
            )
            .unwrap(),
            token: gateway_token,
            url: server.url.clone(),
            _dir: gateway_dir,
        };
        gateway
            .client
            .unlock(&server.profile, &server.header, PHRASE)
            .unwrap();

        // Desktop: import through the same path as the native command (secure store = memory).
        let root = tempfile::tempdir().unwrap();
        let hints = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hints.clone();
        let state = AppState::new(
            root.path().to_path_buf(),
            Arc::new(MemoryStore::default()),
            Arc::new(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }),
        );
        // A credential for another origin is refused once a server is configured.
        state
            .update_config(|config| config.select_origin(&server.url))
            .unwrap();
        let foreign = parse_credential(&credential_json(
            "https://elsewhere.test",
            &server.vault.to_string(),
            &desktop_id.to_string(),
            &desktop_token,
        ))
        .unwrap();
        assert_eq!(
            crate::verify_and_activate_test_credential(&state, Arc::new(foreign))
                .await
                .unwrap_err()
                .code,
            "origin-binding"
        );
        // A wrong token is rejected by the real server before anything is stored.
        let wrong = parse_credential(&credential_json(
            &server.url,
            &server.vault.to_string(),
            &desktop_id.to_string(),
            TOKEN,
        ))
        .unwrap();
        assert_eq!(
            crate::verify_and_activate_test_credential(&state, Arc::new(wrong))
                .await
                .unwrap_err()
                .code,
            "revoked"
        );
        let credential = parse_credential(&credential_json(
            &server.url,
            &server.vault.to_string(),
            &desktop_id.to_string(),
            &desktop_token,
        ))
        .unwrap();
        crate::verify_and_activate_test_credential(&state, Arc::new(credential))
            .await
            .unwrap();
        let session = state.session().await.unwrap().unwrap();
        let key = state
            .store
            .get(&session.binding.db_key_account())
            .unwrap()
            .unwrap()
            .to_vec();

        // Reimport of the same credential keeps the database key and identity.
        let again = parse_credential(&credential_json(
            &server.url,
            &server.vault.to_string(),
            &desktop_id.to_string(),
            &desktop_token,
        ))
        .unwrap();
        crate::verify_and_activate_test_credential(&state, Arc::new(again))
            .await
            .unwrap();
        let session = state.session().await.unwrap().unwrap();
        assert_eq!(
            state
                .store
                .get(&session.binding.db_key_account())
                .unwrap()
                .unwrap()
                .to_vec(),
            key
        );

        let vault = sync::fetch_vault(
            &session.api,
            &session.binding.vault_id,
            &session.binding.device_id,
        )
        .await
        .unwrap();
        let (profile, header) = sync::vault_header(&vault).unwrap();
        crate::unlock_with(
            &state,
            &session,
            profile,
            header,
            zeroize::Zeroizing::new(PHRASE.into()),
            vault.profile_fingerprint.clone(),
        )
        .await
        .unwrap();
        assert_eq!(
            session.status.lock().unwrap().vault,
            Some(VaultSummary {
                epoch: 1,
                fingerprint: server.fingerprint.clone()
            })
        );

        until("live websocket ready and gateways discovered", 20, || {
            let status = session.status.lock().unwrap();
            status.live && status.gateways_known
        })
        .await;

        let draft = session
            .save_draft(&routed(
                input("draft-new", "", "hello", &[ADDRESS], "0"),
                &gateway_id.to_string(),
                "sim-1",
            ))
            .unwrap();
        let draft_id: peppy_client_core::DraftId = draft.id.parse().unwrap();
        session.request_work();
        until("first draft revision accepted on the server", 20, || {
            session.client.draft_sync_status(draft_id).unwrap().state
                == peppy_client_core::DraftSyncState::Synced
        })
        .await;
        let draft = session
            .save_draft(&routed(
                input(
                    &draft.id,
                    &draft.conversation_id,
                    "hello from desktop",
                    &[ADDRESS],
                    &draft.revision,
                ),
                &gateway_id.to_string(),
                "sim-1",
            ))
            .unwrap();
        let send = routed(
            input(&draft.id, "", "", &[], &draft.revision),
            &gateway_id.to_string(),
            "sim-1",
        );
        let result = crate::send_draft_for_window(&state, crate::tray::MAIN, session.clone(), send)
            .await
            .unwrap();
        assert!(result.accepted && result.status == "queued-local");
        until("outbox uploaded and acknowledged", 20, || {
            session.client.pending_outbox_batch(10).unwrap().is_empty()
        })
        .await;

        // Gateway executes the command once and reports Sent; the desktop learns it over WS.
        gateway.sync().await;
        let command = gateway
            .client
            .pending_commands()
            .unwrap()
            .into_iter()
            .next()
            .expect("gateway received the routed command");
        assert_eq!(command.subscription_id, "sim-1");
        let changes: peppy_hosted_api::drafts::DraftChangesResponse = session
            .api
            .get_json("/v1/drafts?after=0&limit=10", crate::net::MAX_JSON_BYTES)
            .await
            .unwrap();
        assert!(changes.changes.iter().any(|change| matches!(
            change,
            peppy_hosted_api::drafts::DraftChange::Terminal {
                draft_id: sent_draft,
                reason: peppy_hosted_api::drafts::DraftTerminalReason::Sent,
                command_id: Some(sent_command),
                ..
            } if *sent_draft == draft_id.0 && *sent_command == command.command_id.0
        )));
        assert!(matches!(
            gateway
                .client
                .begin_send_attempt(command.command_id)
                .unwrap(),
            PermitDecision::Permit(_)
        ));
        gateway
            .client
            .record_send_result(command.command_id, SendResult::Sent)
            .unwrap();
        gateway.sync().await;
        let conversation =
            peppy_client_core::ConversationId::from_str(&draft.conversation_id).unwrap();
        until("sent status delivered over the live connection", 20, || {
            session
                .client
                .messages(conversation)
                .unwrap()
                .iter()
                .any(|message| {
                    message.send_state == Some(peppy_client_core::SendState::Sent)
                        && message.payload.body == "hello from desktop"
                })
        })
        .await;

        // Incoming carrier SMS captured by the gateway reaches the desktop as unread.
        gateway
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: ADDRESS.into(),
                body: "reply from phone".into(),
                provider_message_id: Some("p-1".into()),
                imported: false,
            })
            .unwrap();
        gateway.sync().await;
        until("incoming message applied", 20, || {
            session
                .client
                .list_conversations()
                .unwrap()
                .iter()
                .any(|c| c.unread_count >= 1)
        })
        .await;
        let (snapshot, _) = session
            .snapshot(
                None,
                None,
                crate::head(),
                Some(server.url.clone()),
                crate::notifications::NotificationPreferences::default(),
            )
            .unwrap();
        assert_eq!(snapshot.connection.state, "connected");
        assert!(snapshot
            .conversations
            .iter()
            .any(|c| c.preview == "reply from phone"
                || c.messages.iter().any(|m| m.body == "reply from phone")));
        assert_sanitized(&serde_json::to_string(&snapshot).unwrap(), root.path());
        assert!(
            hints.load(std::sync::atomic::Ordering::Relaxed) > 0,
            "state hints were emitted"
        );

        // Revocation stops networking and is visible; local data stays.
        let http = reqwest::Client::new();
        http.post(format!("{}/v1/devices/{}/revoke", server.url, desktop_id.0))
            .bearer_auth(&server.owner)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        session.request_work();
        until("revocation observed", 40, || {
            session.status.lock().unwrap().revoked
        })
        .await;
        let (snapshot, _) = session
            .snapshot(
                None,
                None,
                crate::head(),
                None,
                crate::notifications::NotificationPreferences::default(),
            )
            .unwrap();
        assert_eq!(
            (snapshot.connection.state, snapshot.connection.error_code),
            ("error", Some("revoked"))
        );
        assert!(!snapshot.conversations.is_empty());

        state.close_session().await;
        server.shutdown().await;
    }

    async fn desktop(
        server: &Server,
        device: DeviceId,
        token: &str,
    ) -> (tempfile::TempDir, AppState, Arc<Session>) {
        desktop_with_notifier(server, device, token, Arc::new(|| {}), |_| {}).await
    }

    async fn desktop_with_notifier(
        server: &Server,
        device: DeviceId,
        token: &str,
        notifier: Notifier,
        on_session: impl FnOnce(&Arc<Session>),
    ) -> (tempfile::TempDir, AppState, Arc<Session>) {
        let (root, state, session) =
            desktop_locked(server, device, token, notifier, on_session).await;
        unlock_desktop(&state, &session).await;
        (root, state, session)
    }

    /// A desktop session that has not been unlocked: connected and replaying, without keys.
    async fn desktop_locked(
        server: &Server,
        device: DeviceId,
        token: &str,
        notifier: Notifier,
        on_session: impl FnOnce(&Arc<Session>),
    ) -> (tempfile::TempDir, AppState, Arc<Session>) {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::new(
            root.path().to_path_buf(),
            Arc::new(MemoryStore::default()),
            notifier,
        );
        let credential = parse_credential(&credential_json(
            &server.url,
            &server.vault.to_string(),
            &device.to_string(),
            token,
        ))
        .unwrap();
        crate::verify_and_activate_test_credential(&state, Arc::new(credential))
            .await
            .unwrap();
        let session = state.session().await.unwrap().unwrap();
        on_session(&session);
        (root, state, session)
    }

    /// Fetches the vault header and unlocks a desktop session, as the native unlock does.
    async fn unlock_desktop(state: &AppState, session: &Arc<Session>) {
        let vault = sync::fetch_vault(
            &session.api,
            &session.binding.vault_id,
            &session.binding.device_id,
        )
        .await
        .unwrap();
        let (profile, header) = sync::vault_header(&vault).unwrap();
        crate::unlock_with(
            state,
            session,
            profile,
            header,
            zeroize::Zeroizing::new(PHRASE.into()),
            vault.profile_fingerprint.clone(),
        )
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires TEST_DATABASE_URL plus the local SeaweedFS S3 from test.env; run with --include-ignored"]
    async fn real_server_mms_streaming_transfer_and_public_copy() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let server = start().await;
        let (sender_id, sender_token) = server.add_test_device("device").await;
        let (receiver_id, receiver_token) = server.add_test_device("device").await;
        let (gateway_id, gateway_token) = server.add_test_device("gateway").await;
        reqwest::Client::new().post(format!("{}/v1/capabilities", server.url)).bearer_auth(&gateway_token)
            .json(&json!({"simulator":true,"capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available","mms":"available","mms_content_version":2}]}}))
            .send().await.unwrap().error_for_status().unwrap();
        let (sender_root, sender_state, sender) = desktop(&server, sender_id, &sender_token).await;
        let (_receiver_root, receiver_state, receiver) =
            desktop(&server, receiver_id, &receiver_token).await;
        until("sender gateways discovered", 20, || {
            sender.status.lock().unwrap().gateways_known
        })
        .await;

        let png = sender_root.path().join("holiday photo.png");
        std::fs::write(&png, sample_png(300, 200)).unwrap();
        let s = sender.clone();
        let picked = sync::blocking(move || s.prepare_attachment(&png))
            .await
            .unwrap();
        let mut draft = input("draft-new", "", "photo", &[ADDRESS], "0");
        draft.attachment_ids = vec![picked.id.clone()];
        let draft = sender.save_draft(&draft).unwrap();
        let result = sender
            .send_draft(&routed(
                input(&draft.id, "", "", &[], &draft.revision),
                &gateway_id.to_string(),
                "sim-1",
            ))
            .unwrap();
        assert!(result.accepted);
        until(
            "ciphertext streamed, finalized and the held MMS uploaded",
            30,
            || {
                sender.client.pending_uploads().unwrap().is_empty()
                    && sender.client.pending_outbox_batch(10).unwrap().is_empty()
            },
        )
        .await;
        assert!(sender.transfer_errors.lock().unwrap().is_empty());

        // Another desktop downloads the ciphertext by streaming and installs it through core.
        let attachment = peppy_client_core::AttachmentId::from_str(&picked.id).unwrap();
        until("receiver downloaded and verified the media", 40, || {
            receiver
                .client
                .attachment_info(attachment)
                .is_ok_and(|info| info.state == peppy_client_core::AttachmentState::Available)
        })
        .await;
        let (snapshot, _) = receiver
            .snapshot(
                Some(&draft.conversation_id),
                None,
                crate::head(),
                None,
                crate::notifications::NotificationPreferences::default(),
            )
            .unwrap();
        let view = snapshot
            .conversations
            .iter()
            .flat_map(|c| &c.messages)
            .flat_map(|m| &m.attachments)
            .find(|a| a.id == picked.id)
            .unwrap();
        assert_eq!(view.state, peppy_desktop_api::AttachmentStateDto::Ready);
        assert!(view
            .preview_url
            .as_deref()
            .unwrap()
            .starts_with("data:image/png;base64,"));

        // Public copy: separate re-encoded upload; retrievable without credentials.
        let remote = sender
            .client
            .attachment_remote_object_id(attachment)
            .unwrap()
            .expect("upload recorded the server object");
        let copy = crate::create_public_copy(&sender, attachment, "holiday photo.png", &remote)
            .await
            .unwrap();
        assert!(copy
            .url
            .starts_with(&format!("{}/file/mms-usercontent/", server.url)));
        assert!(copy.url.ends_with("/holidayphoto.png"));
        let response = reqwest::get(&copy.url).await.unwrap();
        assert_eq!(response.status(), 200);
        let bytes = response.bytes().await.unwrap();
        assert_eq!(image::load_from_memory(&bytes).unwrap().width(), 300);

        // The gateway receives the MMS command but no permit until media is verified locally.
        let gateway_dir = tempfile::tempdir().unwrap();
        let gateway = Gateway {
            client: Client::open(
                ClientConfig {
                    database_path: gateway_dir.path().join("gateway.db"),
                    vault_id: server.vault,
                    device_id: gateway_id,
                },
                DatabaseKey::new(&[4; 32]).unwrap(),
            )
            .unwrap(),
            token: gateway_token,
            url: server.url.clone(),
            _dir: gateway_dir,
        };
        gateway
            .client
            .unlock(&server.profile, &server.header, PHRASE)
            .unwrap();
        gateway.sync().await;
        let command = gateway
            .client
            .pending_commands()
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert!(matches!(
            gateway
                .client
                .begin_send_attempt(command.command_id)
                .unwrap(),
            PermitDecision::Blocked(peppy_client_core::PermitBlock::MediaUnavailable)
        ));

        sender_state.close_session().await;
        receiver_state.close_session().await;
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires TEST_DATABASE_URL (local PostgreSQL); run with --include-ignored"]
    async fn real_server_snapshot_resync_reports_progress_before_history() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let server = start().await;
        let (late_id, late_token) = server.add_test_device("device").await;
        let (gateway_id, gateway_token) = server.add_test_device("gateway").await;
        let gateway_dir = tempfile::tempdir().unwrap();
        let gateway = Client::open(
            ClientConfig {
                database_path: gateway_dir.path().join("gateway.db"),
                vault_id: server.vault,
                device_id: gateway_id,
            },
            DatabaseKey::new(&[5; 32]).unwrap(),
        )
        .unwrap();
        gateway
            .unlock(&server.profile, &server.header, PHRASE)
            .unwrap();
        // Span multiple apply batches so the asynchronous sampler can observe applying.
        for n in 0..(peppy_client_core::MAX_APPLY_BATCH * 2 + 200) {
            gateway
                .capture_incoming(IncomingSms {
                    conversation_id: None,
                    sender_address: "+15555550999".into(),
                    body: format!("history {n}"),
                    provider_message_id: Some(format!("history-{n}")),
                    imported: false,
                })
                .unwrap();
        }
        let http = reqwest::Client::new();
        let envelopes = gateway.pending_outbox().unwrap();
        assert!(
            envelopes.len() > peppy_client_core::MAX_APPLY_BATCH * 2,
            "history must span multiple apply batches"
        );
        for envelope in envelopes {
            http.post(format!("{}/v1/events", server.url))
                .bearer_auth(&gateway_token)
                .json(&envelope)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        sqlx::query("UPDATE event_log SET created_at=now()-interval '40 days' WHERE vault_id=$1")
            .bind(server.vault.0)
            .execute(&server.pool)
            .await
            .unwrap();
        assert!(
            peppy_server::api::prune_replay_log(&server.pool, Duration::from_secs(30 * 86_400))
                .await
                .unwrap()
                > 0
        );
        assert_eq!(
            http.get(format!("{}/v1/events?after=0", server.url))
                .bearer_auth(&late_token)
                .send()
                .await
                .unwrap()
                .status(),
            409
        );

        let (ticks, mut receiver) =
            tokio::sync::mpsc::unbounded_channel::<std::sync::mpsc::Sender<()>>();
        let sampling_ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let notifier_ready = sampling_ready.clone();
        let notified_session = Arc::new(std::sync::OnceLock::<std::sync::Weak<Session>>::new());
        let notifier_session = notified_session.clone();
        let (session_sender, session_receiver) = tokio::sync::oneshot::channel();
        let samples = Arc::new(std::sync::Mutex::new(Vec::new()));
        let collected = samples.clone();
        let sampler = tokio::spawn(async move {
            let sampling_session: Arc<Session> = session_receiver.await.unwrap();
            while let Some(ack_sender) = receiver.recv().await {
                let session = sampling_session.clone();
                let sample = tokio::task::spawn_blocking(move || {
                    session
                        .snapshot_with_metadata_only(
                            None,
                            None,
                            crate::head(),
                            None,
                            crate::notifications::NotificationPreferences::default(),
                            true,
                        )
                        .unwrap()
                        .0
                })
                .await
                .unwrap();
                let visible = !sample.conversations.is_empty();
                collected
                    .lock()
                    .unwrap()
                    .push((sample.sync_progress, visible));
                let _ = ack_sender.send(());
            }
        });
        let (_root, state, session) = desktop_with_notifier(
            &server,
            late_id,
            &late_token,
            Arc::new(move || {
                if notifier_ready.load(std::sync::atomic::Ordering::Acquire) {
                    let (ack_sender, ack_receiver) = std::sync::mpsc::channel();
                    if ticks.send(ack_sender).is_ok()
                        && notifier_session
                            .get()
                            .and_then(std::sync::Weak::upgrade)
                            .is_some_and(|session| session.snapshot_applying())
                    {
                        let _ = ack_receiver.recv_timeout(Duration::from_secs(5));
                    }
                }
            }),
            |session| {
                let _ = notified_session.set(Arc::downgrade(session));
                let _ = session_sender.send(session.clone());
                sampling_ready.store(true, std::sync::atomic::Ordering::Release);
            },
        )
        .await;
        until("snapshot history visible", 60, || {
            !session.client.list_conversations().unwrap().is_empty()
        })
        .await;
        until("live after snapshot", 20, || {
            session.status.lock().unwrap().live
        })
        .await;
        until("current progress after applying with history", 30, || {
            let samples = samples.lock().unwrap();
            let mut applying_seen = false;
            samples.iter().any(|(progress, visible)| {
                let phase = serde_json::to_value(progress).unwrap();
                if phase["phase"] == "applying" {
                    applying_seen = true;
                }
                applying_seen && *visible && phase["phase"] == "current"
            })
        })
        .await;
        state.close_session().await;
        sampler.abort();
        let serialized: Vec<_> = samples
            .lock()
            .unwrap()
            .iter()
            .map(|(progress, visible)| (serde_json::to_value(progress).unwrap(), *visible))
            .collect();
        assert!(
            serialized
                .iter()
                .any(|(p, visible)| p["phase"] == "receiving"
                    && !p["snapshotExpected"].is_null()
                    && !visible),
            "no receiving snapshot progress before history: {serialized:?}"
        );
        assert!(
            serialized.iter().any(|(p, _)| p["phase"] == "applying"),
            "no applying snapshot progress: {serialized:?}"
        );
        assert!(
            serialized.iter().any(|(p, _)| p["phase"] == "current"),
            "no final current progress: {serialized:?}"
        );
        server.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires TEST_DATABASE_URL (local PostgreSQL); run with --include-ignored"]
    async fn real_server_expired_cursor_resyncs_by_staged_snapshot_then_goes_live() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let server = start().await;
        let (first_id, first_token) = server.add_test_device("device").await;
        let (late_id, late_token) = server.add_test_device("device").await;
        let (gateway_id, gateway_token) = server.add_test_device("gateway").await;
        reqwest::Client::new().post(format!("{}/v1/capabilities", server.url)).bearer_auth(&gateway_token)
            .json(&json!({"simulator":true,"capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available","mms":"unsupported"}]}}))
            .send().await.unwrap().error_for_status().unwrap();
        let (_first_root, first_state, first) = desktop(&server, first_id, &first_token).await;
        until("gateways discovered", 20, || {
            first.status.lock().unwrap().gateways_known
        })
        .await;
        let draft = first
            .save_draft(&routed(
                input("draft-new", "", "history one", &[ADDRESS], "0"),
                &gateway_id.to_string(),
                "sim-1",
            ))
            .unwrap();
        let draft_id = peppy_client_core::DraftId::from_str(&draft.id).unwrap();
        first.request_work();
        until("history draft synced", 20, || {
            first.client.draft_sync_status(draft_id).unwrap().state
                == peppy_client_core::DraftSyncState::Synced
        })
        .await;
        assert!(
            crate::send_draft_for_window(
                &first_state,
                crate::tray::MAIN,
                first.clone(),
                routed(
                    input(&draft.id, "", "", &[], &draft.revision),
                    &gateway_id.to_string(),
                    "sim-1"
                ),
            )
            .await
            .unwrap()
            .accepted
        );
        until("history uploaded", 20, || {
            first.client.pending_outbox_batch(10).unwrap().is_empty()
        })
        .await;
        first_state.close_session().await;

        // Expire the whole transport log; immutable encrypted records remain for snapshots.
        sqlx::query("UPDATE event_log SET created_at=now()-interval '40 days' WHERE vault_id=$1")
            .bind(server.vault.0)
            .execute(&server.pool)
            .await
            .unwrap();
        assert!(
            peppy_server::api::prune_replay_log(&server.pool, Duration::from_secs(30 * 86_400))
                .await
                .unwrap()
                > 0
        );

        // A late device's replay from cursor 0 now gets 409 resync_required and stages a snapshot.
        let expired = reqwest::Client::new()
            .get(format!("{}/v1/events?after=0", server.url))
            .bearer_auth(&late_token)
            .send()
            .await
            .unwrap();
        assert_eq!(expired.status(), 409);
        let (_late_root, late_state, late) = desktop(&server, late_id, &late_token).await;
        let conversation =
            peppy_client_core::ConversationId::from_str(&draft.conversation_id).unwrap();
        until("snapshot history drained and applied", 30, || {
            late.client
                .messages(conversation)
                .unwrap()
                .iter()
                .any(|m| m.payload.body == "history one")
        })
        .await;
        assert!(
            !late.client.restore_guarded().unwrap(),
            "a desktop resync never sets the gateway restore guard"
        );
        until("live after resync", 20, || late.status.lock().unwrap().live).await;

        // New live traffic after the snapshot high-water applies over the socket.
        let gateway_dir = tempfile::tempdir().unwrap();
        let gateway = Gateway {
            client: Client::open(
                ClientConfig {
                    database_path: gateway_dir.path().join("gateway.db"),
                    vault_id: server.vault,
                    device_id: gateway_id,
                },
                DatabaseKey::new(&[5; 32]).unwrap(),
            )
            .unwrap(),
            token: gateway_token,
            url: server.url.clone(),
            _dir: gateway_dir,
        };
        gateway
            .client
            .unlock(&server.profile, &server.header, PHRASE)
            .unwrap();
        gateway
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550999".into(),
                body: "after resync".into(),
                provider_message_id: Some("p-9".into()),
                imported: false,
            })
            .unwrap();
        let http = reqwest::Client::new();
        for envelope in gateway.client.pending_outbox().unwrap() {
            http.post(format!("{}/v1/events", server.url))
                .bearer_auth(&gateway.token)
                .json(&envelope)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        until("live event after the snapshot applied", 20, || {
            late.client
                .list_conversations()
                .unwrap()
                .iter()
                .any(|c| c.unread_count == 1)
        })
        .await;
        late_state.close_session().await;
        server.shutdown().await;
    }

    /// A received (not self-uploaded) MMS image can be published from another desktop of the
    /// same vault through the explicit native path: the receiving desktop learns the server
    /// object ID from the bounded download metadata, re-encodes a separate copy, and the server
    /// authorizes creation by same-vault access. The private original stays private.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires TEST_DATABASE_URL plus the local SeaweedFS S3 from test.env; run with --include-ignored"]
    async fn real_server_received_image_can_be_published_as_a_separate_copy() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let server = start().await;
        let (sender_id, sender_token) = server.add_test_device("device").await;
        let (receiver_id, receiver_token) = server.add_test_device("device").await;
        let (gateway_id, gateway_token) = server.add_test_device("gateway").await;
        reqwest::Client::new().post(format!("{}/v1/capabilities", server.url)).bearer_auth(&gateway_token)
            .json(&json!({"simulator":true,"capabilities":{"sims":[{"subscription_id":"sim-1","sms":"available","mms":"available","mms_content_version":2}]}}))
            .send().await.unwrap().error_for_status().unwrap();
        let (sender_root, sender_state, sender) = desktop(&server, sender_id, &sender_token).await;
        let (_receiver_root, receiver_state, receiver) =
            desktop(&server, receiver_id, &receiver_token).await;
        until("sender gateways discovered", 20, || {
            sender.status.lock().unwrap().gateways_known
        })
        .await;

        let png = sender_root.path().join("received photo.png");
        std::fs::write(&png, sample_png(120, 90)).unwrap();
        let s = sender.clone();
        let picked = sync::blocking(move || s.prepare_attachment(&png))
            .await
            .unwrap();
        let mut draft = input("draft-new", "", "photo", &[ADDRESS], "0");
        draft.attachment_ids = vec![picked.id.clone()];
        let draft = sender.save_draft(&draft).unwrap();
        assert!(
            sender
                .send_draft(&routed(
                    input(&draft.id, "", "", &[], &draft.revision),
                    &gateway_id.to_string(),
                    "sim-1"
                ))
                .unwrap()
                .accepted
        );
        until("sender uploaded the private ciphertext", 30, || {
            sender.client.pending_uploads().unwrap().is_empty()
                && sender.client.pending_outbox_batch(10).unwrap().is_empty()
        })
        .await;

        let attachment = peppy_client_core::AttachmentId::from_str(&picked.id).unwrap();
        until(
            "receiver downloaded and verified the received image",
            40,
            || {
                receiver
                    .client
                    .attachment_info(attachment)
                    .is_ok_and(|info| info.state == peppy_client_core::AttachmentState::Available)
            },
        )
        .await;
        // The receiving desktop never uploaded this object; its server ID came from the
        // authenticated download metadata.
        let remote = receiver
            .client
            .attachment_remote_object_id(attachment)
            .unwrap()
            .expect("download recorded the server object ID");
        assert_eq!(
            Some(remote.clone()),
            sender
                .client
                .attachment_remote_object_id(attachment)
                .unwrap()
        );

        // Explicit native publication path (the command adds the native confirmation dialog).
        let info = receiver.client.attachment_info(attachment).unwrap();
        let prepared = crate::prepare_public_copy(&receiver, attachment, &info.display_name)
            .await
            .unwrap();
        assert!(
            crate::public_copy_prompt(&info.display_name, &prepared).contains("receivedphoto.png")
        );
        let copy = crate::upload_public_copy(&receiver, attachment, &remote, prepared)
            .await
            .expect("same-vault receiver may create a separate public copy");
        assert!(copy.url.ends_with("/receivedphoto.png"));
        let public = reqwest::get(&copy.url).await.unwrap();
        assert_eq!(public.status(), 200);
        let public = public.bytes().await.unwrap();
        let decoded = image::load_from_memory(&public).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (120, 90));

        // The original stays private ciphertext: unauthenticated access is refused, and the public
        // bytes are a different object from the private ciphertext.
        let anonymous = reqwest::get(format!("{}/v1/attachments/{remote}", server.url))
            .await
            .unwrap();
        assert_eq!(anonymous.status(), 401);
        let private = reqwest::Client::new()
            .get(format!("{}/v1/attachments/{remote}", server.url))
            .bearer_auth(&receiver_token)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_ne!(private.as_ref(), public.as_ref());
        assert!(
            image::load_from_memory(&private).is_err(),
            "private object is ciphertext, not an image"
        );

        sender_state.close_session().await;
        receiver_state.close_session().await;
        server.shutdown().await;
    }
}

/// Network conversations on the desktop session: snapshot merge, history and windows, mark-read,
/// in-memory drafts and send. Records are journaled through `NetworkSeed` (test-support only).
pub(crate) mod network_session {
    use super::*;
    use crate::dto::{ConversationSource, MessageWindowRequestView};
    use crate::notifications::NotificationPreferences;
    use crate::AppState;
    use peppy_client_core::EnvelopePurpose;
    use peppy_client_core::{
        networks::payload::{
            network_conversation_id, network_message_id, NetworkAccountStatus, NetworkConversation,
            NetworkConversationKind, NetworkDirection, NetworkMessage, NetworkPlaceholder,
        },
        ConversationFolder, MessageId, NetworkSeed,
    };

    pub(crate) fn conversation(
        remote: &str,
        title: &str,
        updated_at_ms: i64,
    ) -> NetworkConversation {
        NetworkConversation {
            conversation_id: network_conversation_id("whatsapp", "acct", remote),
            network: "whatsapp".into(),
            account_id: "acct".into(),
            remote_ref: remote.into(),
            kind: NetworkConversationKind::Direct,
            title: title.into(),
            participants: Vec::new(),
            ephemeral_timer_s: None,
            updated_at_ms,
        }
    }

    pub(crate) fn incoming(
        conv: &NetworkConversation,
        remote_id: &str,
        body: &str,
        sent_at_ms: i64,
    ) -> NetworkMessage {
        NetworkMessage {
            message_id: network_message_id(
                &conv.network,
                &conv.account_id,
                &conv.remote_ref,
                remote_id,
            ),
            conversation_id: conv.conversation_id,
            conversation_ref: conv.remote_ref.clone(),
            network: conv.network.clone(),
            account_id: conv.account_id.clone(),
            remote_id: remote_id.into(),
            request_id: None,
            direction: NetworkDirection::Incoming,
            sender_ref: "alice".into(),
            sender_name: Some("Alice".into()),
            body: body.into(),
            reply_to_remote_id: None,
            sent_at_ms,
            attachments: Vec::new(),
            placeholder: NetworkPlaceholder::None,
            imported: false,
        }
    }

    fn message_id(conv: &NetworkConversation, remote_id: &str) -> MessageId {
        network_message_id(&conv.network, &conv.account_id, &conv.remote_ref, remote_id)
    }

    pub(crate) fn network_session() -> (Fixture, Session) {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = crate::tests::open(&fixture, &fixture.binding, &[]);
        crate::tests::unlock(&session, &fixture);
        (fixture, session)
    }

    #[test]
    fn app_store_excludes_seeded_network_but_keeps_carrier() {
        let (_fixture, mut session) = network_session();
        session.distribution = crate::distribution::Distribution::AppStore;
        let carrier = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "shared needle".into(),
                provider_message_id: Some("store-carrier".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        let conv = conversation("store", "shared needle", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        seed.message(incoming(&conv, "m1", "shared needle", 30))
            .unwrap();
        let page = session
            .client
            .search_local_with_networks(
                peppy_client_core::LocalSearchRequest {
                    query: "needle".into(),
                    kind: Some(peppy_client_core::SearchKind::Message),
                    cursor: None,
                    limit: Some(1),
                },
                session.networks_shown(),
            )
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(
            session
                .check_message_distribution(&message_id(&conv, "m1").to_string())
                .unwrap_err()
                .code,
            "unsupported"
        );
        assert!(page.network_sources.is_empty());
        assert!(!page.has_more.message);
        assert!(page.next_cursor.is_none());
        let (snapshot, _) = session
            .snapshot(
                None,
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        assert!(snapshot
            .conversations
            .iter()
            .any(|view| view.id == carrier.to_string()));
        assert!(snapshot
            .conversations
            .iter()
            .all(|view| view.id != conv.conversation_id.to_string()));
        let (stale, _) = session
            .snapshot(
                Some(&conv.conversation_id.to_string()),
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        assert_eq!(stale.active_conversation_id, Some(carrier.to_string()));
        assert_eq!(
            session
                .snapshot_scoped(
                    &conv.conversation_id.to_string(),
                    None,
                    crate::head(),
                    None,
                    NotificationPreferences::default()
                )
                .err()
                .unwrap()
                .code,
            "unsupported"
        );
        let mut head = crate::head();
        head.pinned_conversation_ids =
            Some(vec![carrier.to_string(), conv.conversation_id.to_string()]);
        let (snapshot, _) = session
            .snapshot(None, None, head, None, NotificationPreferences::default())
            .unwrap();
        assert_eq!(
            snapshot.head.pinned_conversation_ids,
            Some(vec![carrier.to_string()])
        );
        assert_eq!(
            session
                .history_page(
                    &conv.conversation_id.to_string(),
                    &message_id(&conv, "m1").to_string()
                )
                .err()
                .unwrap()
                .code,
            "unsupported"
        );
        assert_eq!(
            session
                .media_page(conv.conversation_id, None, 1)
                .err()
                .unwrap()
                .code,
            "unsupported"
        );
        assert_eq!(
            session
                .send_draft(&input(
                    "blocked",
                    &conv.conversation_id.to_string(),
                    "secret",
                    &[],
                    "0"
                ))
                .err()
                .unwrap()
                .code,
            "unsupported"
        );
        assert_eq!(session.mark_all_read().unwrap(), "1");
        assert_eq!(
            session.client.network_conversations().unwrap()[0].unread_count,
            1
        );
    }

    #[test]
    fn app_store_rejects_network_media_and_keeps_carrier_media() {
        let (fixture, mut session) = network_session();
        let conv = conversation("store-media", "Hidden", 1);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let network = seed
            .available_attachment(&conv, "media", "text/plain", b"network media")
            .unwrap();
        let carrier = session
            .client
            .prepare_attachment_from_bytes(b"carrier", "text/plain", "carrier.txt")
            .unwrap()
            .attachment_id;
        let thumbnail = session
            .client
            .prepare_attachment_from_bytes(b"thumbnail", "image/png", "thumb.png")
            .unwrap()
            .attachment_id;
        assert!(session.check_attachment_distribution(network).is_ok());
        session.distribution = crate::distribution::Distribution::AppStore;
        assert_eq!(
            session
                .check_attachment_distribution(network)
                .unwrap_err()
                .code,
            "unsupported"
        );
        assert!(session.check_attachment_distribution(carrier).is_ok());
        let destination = fixture.dir.path().join("blocked-network-media");
        assert_eq!(
            session
                .save_attachment(&network.to_string(), &destination)
                .unwrap_err()
                .code,
            "unsupported"
        );
        assert!(!destination.exists());
        let acquisition = session
            .client
            .begin_mms_acquisition(peppy_client_core::MmsAcquisitionInput {
                source: peppy_client_core::MmsSource {
                    source_generation: "overlap".into(),
                    subscription_id: "sim".into(),
                    provider_message_id: "media".into(),
                    provider_thread_id: Some("thread".into()),
                },
                direction: peppy_client_core::Direction::Incoming,
                sender_address: Some("+15555550100".into()),
                recipients: vec![],
                subject: None,
                body: "carrier".into(),
                imported: false,
                observed_at_ms: 1,
                provider_read: None,
                transaction_id: None,
            })
            .unwrap();
        session
            .client
            .set_mms_acquisition_part(&acquisition.acquisition_id, "part", network)
            .unwrap();
        session
            .client
            .set_mms_acquisition_part(&acquisition.acquisition_id, "carrier-part", carrier)
            .unwrap();
        session
            .client
            .set_mms_acquisition_part_metadata(
                &acquisition.acquisition_id,
                "carrier-part",
                None,
                None,
                None,
                Some(thumbnail),
            )
            .unwrap();
        session
            .client
            .mark_attachment_uploaded(carrier, &uuid::Uuid::new_v4().to_string())
            .unwrap();
        session
            .client
            .mark_attachment_uploaded(thumbnail, &uuid::Uuid::new_v4().to_string())
            .unwrap();
        let carrier_conversation = session
            .client
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap()
            .conversation_id;
        assert_eq!(
            session
                .check_attachment_distribution(network)
                .unwrap_err()
                .code,
            "unsupported",
            "shared IDs fail closed"
        );
        assert!(session.check_attachment_distribution(carrier).is_ok());
        assert!(session.check_attachment_distribution(thumbnail).is_ok());
        let carrier_destination = fixture.dir.path().join("carrier-media");
        session
            .save_attachment(&carrier.to_string(), &carrier_destination)
            .unwrap();
        assert_eq!(std::fs::read(carrier_destination).unwrap(), b"carrier");
        let mut draft = input("new", &carrier_conversation.to_string(), "hello", &[], "0");
        draft.attachment_ids = vec![network.to_string()];
        assert_eq!(
            session.save_draft(&draft).err().unwrap().code,
            "unsupported"
        );
        draft.attachment_ids = vec![carrier.to_string()];
        assert!(session.save_draft(&draft).is_ok());
        let other = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550200".into(),
                body: "carrier".into(),
                provider_message_id: Some("other-media".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        session.distribution = crate::distribution::Distribution::Direct;
        let mut old = input("new", &other.to_string(), "old", &[], "0");
        old.attachment_ids = vec![network.to_string()];
        let stored = session.save_draft(&old).unwrap();
        session.distribution = crate::distribution::Distribution::AppStore;
        let request = input(&stored.id, &other.to_string(), "", &[], &stored.revision);
        assert_eq!(
            session.send_draft(&request).err().unwrap().code,
            "unsupported"
        );
    }

    #[test]
    fn app_store_rejects_deleted_network_media_but_allows_fresh_local() {
        let (fixture, mut session) = network_session();
        let conv = conversation("deleted-store", "Hidden", 1);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let id = seed
            .downloaded_attachment(&conv, "media", "image/png", &sample_png(1, 1))
            .unwrap();
        seed.message_update(peppy_client_core::networks::payload::NetworkMessageUpdate {
            message_id: message_id(&conv, "media"),
            body: None,
            deleted: true,
            attachments: vec![],
            updated_at_ms: now_ms_for_test() + 1000,
        })
        .unwrap();
        assert!(!session.client.network_attachment_exists(id).unwrap());
        assert!(session.client.open_native_plaintext(id).is_ok());
        session.distribution = crate::distribution::Distribution::AppStore;
        assert_eq!(
            session.check_attachment_distribution(id).unwrap_err().code,
            "unsupported"
        );
        let destination = fixture.dir.path().join("deleted-network-media");
        assert_eq!(
            session
                .save_attachment(&id.to_string(), &destination)
                .unwrap_err()
                .code,
            "unsupported"
        );
        assert!(!destination.exists());
        let file = fixture.dir.path().join("fresh.png");
        std::fs::write(&file, sample_png(1, 1)).unwrap();
        let local = session.prepare_attachment(&file).unwrap();
        assert!(session
            .check_attachment_distribution(local.id.parse().unwrap())
            .is_ok());
    }

    #[test]
    fn app_store_rejects_network_pin_and_folder_but_allows_carrier() {
        let (_fixture, mut session) = network_session();
        let conv = conversation("store-pin", "Hidden", 1);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let carrier = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550111".into(),
                body: "carrier".into(),
                provider_message_id: Some("pin-carrier".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        session.distribution = crate::distribution::Distribution::AppStore;
        assert_eq!(
            session
                .set_visible_conversation_pinned(conv.conversation_id, true)
                .unwrap_err()
                .code,
            "unsupported"
        );
        assert_eq!(
            session
                .set_visible_conversation_folder(conv.conversation_id, ConversationFolder::Archived)
                .unwrap_err()
                .code,
            "unsupported"
        );
        assert!(
            !session
                .client
                .conversation_pin_states(&[conv.conversation_id])
                .unwrap()[0]
                .1
        );
        assert_eq!(
            session
                .client
                .conversation_pin_states(&[conv.conversation_id])
                .unwrap()[0]
                .2,
            ConversationFolder::Inbox
        );
        session
            .set_visible_conversation_pinned(carrier, true)
            .unwrap();
        session
            .set_visible_conversation_folder(carrier, ConversationFolder::Archived)
            .unwrap();
        let state = session.client.conversation_pin_states(&[carrier]).unwrap();
        assert!(state[0].1);
        assert_eq!(state[0].2, ConversationFolder::Archived);
    }

    #[test]
    fn app_store_rejects_parentless_network_folder_without_mutation() {
        let (_fixture, mut session) = network_session();
        let conv = conversation("orphan-folder", "Hidden", 1);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.message(incoming(&conv, "orphan", "hello", 30))
            .unwrap();
        assert!(!session
            .client
            .network_conversation_exists(conv.conversation_id)
            .unwrap());
        assert_eq!(
            session
                .client
                .network_message_conversation(message_id(&conv, "orphan"))
                .unwrap(),
            Some(conv.conversation_id)
        );
        session.distribution = crate::distribution::Distribution::AppStore;
        let before = session.client.pending_outbox_count().unwrap();
        let state = session
            .client
            .conversation_pin_states(&[conv.conversation_id])
            .unwrap();
        assert!(session
            .set_visible_conversation_folder(conv.conversation_id, ConversationFolder::Archived)
            .is_err());
        assert_eq!(session.client.pending_outbox_count().unwrap(), before);
        assert_eq!(
            session
                .client
                .conversation_pin_states(&[conv.conversation_id])
                .unwrap(),
            state
        );
        session.distribution = crate::distribution::Distribution::Direct;
        session
            .set_visible_conversation_folder(conv.conversation_id, ConversationFolder::Archived)
            .unwrap();
    }

    #[tokio::test]
    async fn app_store_rejects_network_media_before_public_copy_preparation() {
        let (_fixture, mut session) = network_session();
        let conv = conversation("store-publish", "Hidden", 1);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let network = seed
            .available_attachment(&conv, "media", "image/png", &sample_png(1, 1))
            .unwrap();
        assert!(crate::contacts::session_avatar(&session, &mut 1, network).is_some());
        session.distribution = crate::distribution::Distribution::AppStore;
        assert!(crate::contacts::session_avatar(&session, &mut 1, network).is_none());
        assert!(crate::contacts::local_photo_bytes(&session, network).is_none());
        let result =
            crate::prepare_public_copy(&std::sync::Arc::new(session), network, "hidden.png").await;
        assert_eq!(result.err().unwrap().code, "unsupported");
    }

    #[test]
    fn network_conversations_merge_into_the_snapshot_with_source_pin_and_folder() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        seed.message(incoming(&conv, "m1", "hi", 30)).unwrap();
        seed.pin(conv.conversation_id, true, 1).unwrap();
        seed.folder(conv.conversation_id, ConversationFolder::Spam, 1)
            .unwrap();
        let id = conv.conversation_id.to_string();

        let (snapshot, _) = session
            .snapshot(
                None,
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        let view = snapshot
            .conversations
            .iter()
            .find(|view| view.id == id)
            .expect("network row");

        assert_eq!(
            view.source,
            Some(ConversationSource::Network {
                network: "whatsapp".into(),
                account_id: "acct".into(),
                label: "WhatsApp".into(),
                account_state: None,
                account_label: None,
            })
        );
        assert!(view.pinned);
        assert_eq!(view.folder, ConversationFolder::Spam);
        assert_eq!(view.unread, 1);
    }

    #[test]
    fn carrier_rows_keep_no_source() {
        let (_fixture, session) = network_session();
        let captured = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "carrier".into(),
                provider_message_id: Some("carrier-source".into()),
                imported: false,
            })
            .unwrap();
        let (snapshot, _) = session
            .snapshot(
                None,
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        let view = snapshot
            .conversations
            .iter()
            .find(|view| view.id == captured.conversation_id.to_string())
            .unwrap();
        assert_eq!(view.source, None);
    }

    #[test]
    fn network_history_and_window_read_through_the_network_store() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        for (remote, sent) in [("m1", 30), ("m2", 40), ("m3", 50)] {
            seed.message(incoming(&conv, remote, remote, sent)).unwrap();
        }
        let id = conv.conversation_id.to_string();

        let window = session
            .message_window(MessageWindowRequestView::Around {
                conversation_id: id.clone(),
                message_id: message_id(&conv, "m2").to_string(),
            })
            .unwrap();
        let ids: Vec<_> = window.messages.iter().map(|m| m.id.clone()).collect();
        assert_eq!(
            ids,
            ["m1", "m2", "m3"].map(|r| message_id(&conv, r).to_string())
        );

        let page = session
            .history_page(&id, &message_id(&conv, "m3").to_string())
            .unwrap();
        let ids: Vec<_> = page.messages.iter().map(|m| m.id.clone()).collect();
        assert_eq!(ids, ["m1", "m2"].map(|r| message_id(&conv, r).to_string()));
        assert!(!page.has_more);
    }

    #[test]
    fn mark_seen_on_a_network_conversation_moves_its_watermark_and_mark_all_covers_them() {
        let (_fixture, session) = network_session();
        let alice = conversation("alice", "Alice", 20);
        let bob = conversation("bob", "Bob", 21);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(alice.clone()).unwrap();
        seed.conversation(bob.clone()).unwrap();
        seed.message(incoming(&alice, "a1", "a1", 30)).unwrap();
        seed.message(incoming(&alice, "a2", "a2", 40)).unwrap();
        seed.message(incoming(&bob, "b1", "b1", 35)).unwrap();
        let unread = |session: &Session, conv: &NetworkConversation| {
            session
                .client
                .network_conversations()
                .unwrap()
                .into_iter()
                .find(|view| view.conversation_id == conv.conversation_id)
                .unwrap()
                .unread_count
        };
        assert_eq!(unread(&session, &alice), 2);

        session
            .mark_seen_scoped(
                &[message_id(&alice, "a1").to_string()],
                Some(alice.conversation_id),
            )
            .unwrap();
        assert_eq!(
            unread(&session, &alice),
            1,
            "a1 moves the watermark only to a1"
        );
        session
            .mark_seen_scoped(
                &[message_id(&alice, "a2").to_string()],
                Some(alice.conversation_id),
            )
            .unwrap();
        assert_eq!(unread(&session, &alice), 0);

        assert_eq!(session.mark_all_read().unwrap(), "1");
        assert_eq!(unread(&session, &bob), 0);
        assert_eq!(session.mark_all_read().unwrap(), "0");
    }

    #[test]
    fn network_drafts_stay_in_memory_with_their_reply_and_refuse_attachments() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        seed.message(incoming(&conv, "m1", "hi", 30)).unwrap();
        let id = conv.conversation_id.to_string();

        let mut draft = input("network-draft", &id, "hello", &[], "0");
        draft.reply_to = Some(message_id(&conv, "m1").to_string());
        let saved = session.save_draft(&draft).unwrap();
        assert_eq!(saved.conversation_id, id);
        assert_eq!(saved.text, "hello");
        assert!(session
            .client
            .compose_drafts()
            .unwrap()
            .iter()
            .all(|carrier| carrier.conversation_id != conv.conversation_id));

        let (snapshot, _) = session
            .snapshot(
                Some(&id),
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        assert_eq!(
            snapshot.draft.as_ref().map(|d| d.text.as_str()),
            Some("hello")
        );

        let mut with_attachment = input("network-draft", &id, "hello", &[], &saved.revision);
        with_attachment.attachment_ids = vec![uuid::Uuid::new_v4().to_string()];
        let refused = session.save_draft(&with_attachment).unwrap_err();
        assert_eq!(refused.code, "invalid-request");

        session.cancel_session();
        let (snapshot, _) = session
            .snapshot(
                Some(&id),
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        assert!(
            snapshot.draft.is_none(),
            "network drafts are cleared with the session"
        );
    }

    #[test]
    fn network_send_without_a_connected_account_creates_no_carrier_draft() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let id = conv.conversation_id.to_string();
        let draft = input("network-send", &id, "hello", &[], "0");

        let error = session.send_draft(&draft).unwrap_err();
        assert_eq!(error.code, "invalid-request");
        assert!(session
            .client
            .compose_drafts()
            .unwrap()
            .iter()
            .all(|carrier| carrier.conversation_id != conv.conversation_id));
    }

    #[test]
    fn a_saved_network_draft_is_gone_after_the_app_locks_and_unlocks() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let id = conv.conversation_id.to_string();
        session
            .save_draft(&input("network-lock", &id, "private", &[], "0"))
            .unwrap();

        session.clear_network_drafts();

        let (snapshot, _) = session
            .snapshot(
                Some(&id),
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        assert!(
            snapshot.draft.is_none(),
            "the draft text must not survive a lock"
        );
        // After unlock the draft starts again from revision 0; the old text is not restored.
        let fresh = session
            .save_draft(&input("network-lock", &id, "", &[], "0"))
            .unwrap();
        assert_eq!(fresh.text, "");
    }

    #[test]
    fn a_network_send_queues_with_its_reply_and_clears_the_in_memory_draft() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.account_state("whatsapp", "acct", NetworkAccountStatus::Connected, "Me")
            .unwrap();
        seed.conversation(conv.clone()).unwrap();
        seed.message(incoming(&conv, "m1", "hi", 30)).unwrap();
        let id = conv.conversation_id.to_string();
        let outbox_before = session.client.pending_outbox_count().unwrap() as u64;

        let mut draft = input("network-send-ok", &id, "hello", &[], "0");
        draft.reply_to = Some(message_id(&conv, "m1").to_string());
        let saved = session.save_draft(&draft).unwrap();
        let sent = session
            .send_draft(&input("network-send-ok", &id, "", &[], &saved.revision))
            .unwrap();

        assert!(sent.accepted);
        assert_eq!(sent.status, "queued-local");
        assert_eq!(
            session.client.pending_outbox_count().unwrap() as u64,
            outbox_before + 1,
            "the network request is one new outbox command"
        );
        assert!(session
            .client
            .compose_drafts()
            .unwrap()
            .iter()
            .all(|carrier| carrier.conversation_id != conv.conversation_id));
        let (snapshot, _) = session
            .snapshot(
                Some(&id),
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        let kept = snapshot.draft.expect("the sent draft keeps its revision");
        assert_eq!(kept.text, "", "the sent text leaves memory");
        assert_eq!(kept.revision, "2");
    }

    fn now_ms_for_test() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap())
            .unwrap()
    }

    #[test]
    fn network_and_carrier_rows_interleave_by_activity_with_pins_first() {
        let (_fixture, session) = network_session();
        let now = now_ms_for_test();
        let carrier = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "carrier".into(),
                provider_message_id: Some("order-carrier".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        let newer = conversation("newer", "Newer", 20);
        let pinned = conversation("pinned", "Pinned", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(newer.clone()).unwrap();
        seed.conversation(pinned.clone()).unwrap();
        // The newer network row is one minute in the future: newer than the carrier row, which
        // was captured now. The pinned row is an hour old but pinned.
        seed.message(incoming(&newer, "n1", "newer", now + 60_000))
            .unwrap();
        seed.message(incoming(&pinned, "p1", "pinned", now - 3_600_000))
            .unwrap();
        seed.pin(pinned.conversation_id, true, 1).unwrap();

        let (snapshot, _) = session
            .snapshot(
                None,
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        let ids: Vec<String> = snapshot
            .conversations
            .iter()
            .map(|view| view.id.clone())
            .collect();
        assert_eq!(
            ids,
            vec![
                pinned.conversation_id.to_string(),
                newer.conversation_id.to_string(),
                carrier.to_string(),
            ]
        );
    }

    #[test]
    fn the_send_wrapper_never_looks_up_a_carrier_draft_for_a_network_send() {
        let (_fixture, session) = network_session();
        let carrier = session
            .save_draft(&input("", "", "carrier", &["+15555550100"], "0"))
            .unwrap();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let network_id = conv.conversation_id.to_string();
        // A network draft that reuses the carrier draft's id must not be read as that carrier draft.
        session
            .save_draft(&input(&carrier.id, &network_id, "network", &[], "0"))
            .unwrap();

        assert!(crate::cleared_draft_after_send_for_conversation(
            &session,
            &carrier.id,
            &network_id,
            true
        )
        .is_none());
        // Carrier behaviour is unchanged: an accepted carrier send returns the stored draft, a refused one nothing.
        assert!(crate::cleared_draft_after_send_for_conversation(
            &session,
            &carrier.id,
            &carrier.conversation_id,
            true
        )
        .is_some());
        assert!(crate::cleared_draft_after_send_for_conversation(
            &session,
            &carrier.id,
            &carrier.conversation_id,
            false
        )
        .is_none());
    }

    /// The pending outbox, decrypted with the fixture vault's keys (the desktop side of the
    /// client-core `decrypted_outbox` helper).
    pub(crate) fn decrypted_outbox(fixture: &Fixture, session: &Session) -> Vec<serde_json::Value> {
        use peppy_crypto::{decrypt, derive_purpose_key, EncryptedEnvelope, KeyPurpose};
        let root = derive_root_key(PHRASE, &fixture.profile).unwrap();
        session
            .client
            .pending_outbox()
            .unwrap()
            .iter()
            .map(|envelope| {
                let purpose = match envelope.purpose {
                    EnvelopePurpose::Event => KeyPurpose::Event,
                    EnvelopePurpose::Command => KeyPurpose::Command,
                };
                let key = derive_purpose_key(&root, &fixture.profile, purpose).unwrap();
                let (nonce, ciphertext) = envelope.ciphertext.split_at(24);
                let encrypted = EncryptedEnvelope {
                    nonce: nonce.try_into().unwrap(),
                    ciphertext: ciphertext.to_vec(),
                };
                let plaintext = decrypt(&key, &envelope.aad_bytes().unwrap(), &encrypted).unwrap();
                serde_json::from_slice(&plaintext).unwrap()
            })
            .collect()
    }

    fn connected_network(session: &Session) -> NetworkSeed<'_> {
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.account_state("whatsapp", "acct", NetworkAccountStatus::Connected, "Me")
            .unwrap();
        seed
    }

    #[test]
    fn native_snapshots_carry_the_connector_account_state_and_label() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.account_state("whatsapp", "acct", NetworkAccountStatus::LoggedOut, "Me")
            .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let id = conv.conversation_id.to_string();

        let (snapshot, _) = session
            .snapshot(
                Some(&id),
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        let view = snapshot
            .conversations
            .iter()
            .find(|view| view.id == id)
            .unwrap();

        assert_eq!(
            view.source,
            Some(ConversationSource::Network {
                network: "whatsapp".into(),
                account_id: "acct".into(),
                label: "WhatsApp".into(),
                account_state: Some(
                    peppy_desktop_api::networks::NetworkAccountStateView::LoggedOut
                ),
                account_label: Some("Me".into()),
            })
        );
    }

    #[test]
    fn a_blank_network_draft_keeps_its_cas_revision_in_snapshots() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let id = conv.conversation_id.to_string();

        let saved = session.save_draft(&input("", &id, "", &[], "0")).unwrap();
        assert_eq!(saved.revision, "1");
        let (snapshot, _) = session
            .snapshot(
                Some(&id),
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        let shown = snapshot
            .draft
            .expect("a saved blank draft is still a draft");
        assert_eq!(
            shown.revision, "1",
            "the composer's next save must present the stored revision"
        );
        let next = session
            .save_draft(&input(&shown.id, &id, "typed", &[], &shown.revision))
            .unwrap();
        assert_eq!(next.revision, "2");
    }

    #[test]
    fn a_save_admitted_before_a_lock_cannot_repopulate_the_network_drafts() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let id = conv.conversation_id.to_string();

        let admitted = session.network_draft_generation();
        session.clear_network_drafts();
        let refused = session
            .save_draft_as_of(&input("late", &id, "late text", &[], "0"), admitted)
            .unwrap_err();

        assert_eq!(refused.code, "session-changed");
        let (snapshot, _) = session
            .snapshot(
                Some(&id),
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        assert!(
            snapshot.draft.is_none(),
            "a fenced save leaves no draft behind"
        );
    }

    #[tokio::test]
    async fn the_send_command_queues_the_request_reply_without_the_carrier_preflight() {
        let (fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed = connected_network(&session);
        seed.conversation(conv.clone()).unwrap();
        seed.message(incoming(&conv, "m1", "hi", 30)).unwrap();
        let id = conv.conversation_id.to_string();
        // The draft is saved without a reply; the reply arrives on the send request only.
        let saved = session
            .save_draft(&input("", &id, "hello", &[], "0"))
            .unwrap();
        let mut request = input(&saved.id, &id, "hello", &[], &saved.revision);
        request.reply_to = Some(message_id(&conv, "m1").to_string());
        let session = Arc::new(session);
        let state = AppState::new(
            fixture.dir.path().to_path_buf(),
            Arc::new(crate::secure_store::MemoryStore::default()),
            Arc::new(|| {}),
        );

        let sent =
            crate::send_draft_for_window(&state, crate::tray::MAIN, session.clone(), request)
                .await
                .unwrap();

        assert!(sent.accepted);
        let queued = decrypted_outbox(&fixture, &session)
            .into_iter()
            .find(|value| value["kind"] == "network_send_request")
            .expect("the send is a network request");
        assert_eq!(queued["body"], "hello");
        assert_eq!(
            queued["reply_to_message_id"],
            message_id(&conv, "m1").to_string()
        );
    }

    #[test]
    fn a_main_window_mark_seen_of_one_network_thread_moves_its_watermark() {
        let (_fixture, session) = network_session();
        let alice = conversation("alice", "Alice", 20);
        let bob = conversation("bob", "Bob", 21);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(alice.clone()).unwrap();
        seed.conversation(bob.clone()).unwrap();
        seed.message(incoming(&alice, "a1", "a1", 30)).unwrap();
        seed.message(incoming(&alice, "a2", "a2", 40)).unwrap();
        seed.message(incoming(&bob, "b1", "b1", 35)).unwrap();
        let carrier = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "carrier".into(),
                provider_message_id: Some("main-mark-carrier".into()),
                imported: false,
            })
            .unwrap()
            .message_id;
        let unread = |conv: &NetworkConversation| {
            session
                .client
                .network_conversations()
                .unwrap()
                .into_iter()
                .find(|view| view.conversation_id == conv.conversation_id)
                .unwrap()
                .unread_count
        };

        // The main window passes no conversation: the ids name the thread.
        session
            .mark_seen_scoped(
                &[
                    message_id(&alice, "a1").to_string(),
                    message_id(&alice, "a2").to_string(),
                ],
                None,
            )
            .unwrap();
        assert_eq!(unread(&alice), 0);

        let thread_and_other =
            [message_id(&bob, "b1"), message_id(&alice, "a1")].map(|id| id.to_string());
        assert!(
            session.mark_seen_scoped(&thread_and_other, None).is_err(),
            "a batch spanning two threads is refused"
        );
        let mixed = [message_id(&bob, "b1"), carrier].map(|id| id.to_string());
        assert!(
            session.mark_seen_scoped(&mixed, None).is_err(),
            "a batch mixing carrier and network messages is refused"
        );
        assert_eq!(unread(&bob), 1, "refused batches move no watermark");
    }

    #[test]
    fn a_snapshot_with_more_rows_than_the_client_batch_cap_still_orders_them() {
        let (_fixture, session) = network_session();
        for index in 0..501 {
            session
                .client
                .capture_incoming(IncomingSms {
                    conversation_id: None,
                    sender_address: format!("+1555{index:07}"),
                    body: "bulk".into(),
                    provider_message_id: Some(format!("bulk-{index}")),
                    imported: false,
                })
                .unwrap();
        }
        let (snapshot, _) = session
            .snapshot(
                None,
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        assert_eq!(snapshot.conversations.len(), 501);
    }

    #[test]
    fn network_media_lists_only_attachments_that_can_be_opened() {
        use peppy_client_core::networks::payload::{NetworkAttachment, NetworkAttachmentState};
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let mut pending = incoming(&conv, "m1", "photo", 30);
        pending.attachments = vec![NetworkAttachment {
            slot: 0,
            attachment: None,
            media_type: "image/png".into(),
            name: "pic.png".into(),
            byte_size: 5,
            state: NetworkAttachmentState::Pending,
        }];
        seed.message(pending).unwrap();

        // Without a media id the attachment cannot be opened, so the Media tab must not list it.
        let page = session.media_page(conv.conversation_id, None, 10).unwrap();
        assert!(page.items.is_empty());
    }

    #[test]
    fn send_then_reload_then_edit_saves_at_the_retained_revision() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed = connected_network(&session);
        seed.conversation(conv.clone()).unwrap();
        seed.message(incoming(&conv, "m1", "hi", 30)).unwrap();
        let id = conv.conversation_id.to_string();
        let saved = session
            .save_draft(&input("", &id, "hello", &[], "0"))
            .unwrap();
        session
            .send_draft(&input(&saved.id, &id, "hello", &[], &saved.revision))
            .unwrap();

        // The renderer reloads: the snapshot must hand back the revision the send left behind.
        let (snapshot, _) = session
            .snapshot(
                Some(&id),
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        let reloaded = snapshot
            .draft
            .expect("the send keeps its revision for the next save");
        assert_eq!(reloaded.revision, "2");
        assert_eq!(reloaded.text, "");

        let edited = session
            .save_draft(&input(
                &reloaded.id,
                &id,
                "edited after send",
                &[],
                &reloaded.revision,
            ))
            .expect("the edit saves without a CAS conflict");
        assert_eq!(edited.revision, "3");
    }

    #[test]
    fn mark_all_moves_the_watermark_to_the_greatest_message_on_a_timestamp_tie() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let by_id = |remote: &str| message_id(&conv, remote);
        let (greater, smaller) = if by_id("tie-1") > by_id("tie-2") {
            ("tie-1", "tie-2")
        } else {
            ("tie-2", "tie-1")
        };
        // Same send time. Insertion order and message-id order disagree: the smaller id is inserted last.
        seed.message(incoming(&conv, greater, "g", 30)).unwrap();
        seed.message(incoming(&conv, smaller, "s", 30)).unwrap();

        assert_eq!(session.mark_all_read().unwrap(), "1");
        // The watermark is the (sent, id) maximum, so the greater id is no longer ahead of it.
        assert!(
            !session
                .client
                .set_network_read_watermark(conv.conversation_id, by_id(greater))
                .unwrap(),
            "mark-all must stop at the greatest (sent, id), not at the last insertion"
        );
    }

    #[test]
    fn mark_seen_moves_the_watermark_to_the_greatest_message_on_a_timestamp_tie() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let by_id = |remote: &str| message_id(&conv, remote);
        let (greater, smaller) = if by_id("tie-1") > by_id("tie-2") {
            ("tie-1", "tie-2")
        } else {
            ("tie-2", "tie-1")
        };
        seed.message(incoming(&conv, greater, "g", 30)).unwrap();
        seed.message(incoming(&conv, smaller, "s", 30)).unwrap();

        session
            .mark_seen_scoped(
                &[by_id(greater).to_string(), by_id(smaller).to_string()],
                None,
            )
            .unwrap();
        assert!(
            !session
                .client
                .set_network_read_watermark(conv.conversation_id, by_id(greater))
                .unwrap(),
            "mark-seen must stop at the greatest (sent, id), not at the last insertion"
        );
    }

    /// The client cursor a viewer sends back for a view cursor (the viewer passes it through unchanged).
    fn client_media_cursor(
        view: &peppy_desktop_api::MediaCursorView,
    ) -> peppy_client_core::MediaCursor {
        peppy_client_core::MediaCursor {
            sort_at_ms: view.sort_at_ms.parse().unwrap(),
            local_order: view.local_order.parse().unwrap(),
            message_id: view.message_id.parse().unwrap(),
            attachment_position: view.attachment_position,
        }
    }

    #[test]
    fn network_media_around_pages_to_the_newer_items_beyond_the_first_window() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        // 60 messages, each with one available attachment. The around window holds the anchor and
        // 49 newer messages, so 10 messages lie beyond the first window.
        let mut media = Vec::new();
        for index in 0..60 {
            let remote = format!("m{index}");
            let attachment = seed
                .available_attachment(
                    &conv,
                    &remote,
                    "image/png",
                    format!("bytes-{index}").as_bytes(),
                )
                .unwrap();
            media.push((remote, attachment.to_string()));
        }
        let (anchor_remote, anchor_attachment) = media[0].clone();
        let around = session
            .media_page_around(
                conv.conversation_id,
                anchor_attachment.parse().unwrap(),
                Some(message_id(&conv, &anchor_remote)),
                40,
            )
            .unwrap();
        let newer_cursor = around
            .newer_cursor
            .as_ref()
            .expect("the window has newer media, so the viewer can page on");

        // Newer pages are ascending from the cursor; a small page exercises next_cursor.
        let mut seen = Vec::new();
        let mut cursor = Some(client_media_cursor(newer_cursor));
        while let Some(current) = cursor.take() {
            let page = session
                .media_page_newer(conv.conversation_id, &current, 4)
                .unwrap();
            seen.extend(page.items.iter().map(|item| item.attachment.id.clone()));
            cursor = page.next_cursor.as_ref().map(client_media_cursor);
        }
        let beyond: Vec<String> = media[50..]
            .iter()
            .map(|(_, attachment)| attachment.clone())
            .collect();
        assert_eq!(
            seen, beyond,
            "the newer pages carry the 10 messages beyond the first window, in order"
        );
    }

    #[test]
    fn a_network_attachment_opens_natively_from_the_media_viewer() {
        let (fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let first = seed
            .available_attachment(&conv, "m1", "image/png", b"one")
            .unwrap();
        let second = seed
            .available_attachment(&conv, "m2", "image/png", b"two")
            .unwrap();
        let third = seed
            .available_attachment(&conv, "m3", "image/png", b"three")
            .unwrap();

        let around = session
            .media_page_around(
                conv.conversation_id,
                second,
                Some(message_id(&conv, "m2")),
                40,
            )
            .unwrap();

        assert_eq!(around.target.attachment.id, second.to_string());
        assert_eq!(
            around.target.message_id,
            message_id(&conv, "m2").to_string()
        );
        let newer: Vec<_> = around
            .newer
            .iter()
            .map(|item| item.attachment.id.clone())
            .collect();
        let older: Vec<_> = around
            .older
            .iter()
            .map(|item| item.attachment.id.clone())
            .collect();
        assert_eq!(
            newer,
            vec![third.to_string()],
            "newer items ascend after the target"
        );
        assert_eq!(
            older,
            vec![first.to_string()],
            "older items descend before the target"
        );

        let destination = fixture.dir.path().join("second.png");
        session
            .save_attachment(&second.to_string(), &destination)
            .unwrap();
        assert_eq!(
            std::fs::read(destination).unwrap(),
            b"two",
            "the attachment's bytes open"
        );
    }

    #[test]
    fn mark_all_lands_on_the_greatest_id_when_more_than_a_page_ties_at_the_newest_time() {
        let (_fixture, session) = network_session();
        let conv = conversation("alice", "Alice", 20);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(conv.clone()).unwrap();
        let remotes: Vec<String> = (0..101).map(|index| format!("t{index:03}")).collect();
        let greatest = remotes
            .iter()
            .max_by_key(|remote| message_id(&conv, remote).to_string())
            .unwrap()
            .clone();
        // All 101 share the newest send time. The greatest id is inserted first, so insertion order
        // and id order disagree: the last inserted message is not the greatest.
        seed.message(incoming(&conv, &greatest, "greatest", 500))
            .unwrap();
        for remote in remotes.iter().filter(|remote| **remote != greatest) {
            seed.message(incoming(&conv, remote, "tied", 500)).unwrap();
        }

        assert_eq!(session.mark_all_read().unwrap(), "1");
        assert!(
            !session
                .client
                .set_network_read_watermark(conv.conversation_id, message_id(&conv, &greatest))
                .unwrap(),
            "mark-all must land on the greatest (sent, id), even beyond a 100-message page"
        );
    }
}

mod conversation_loading_perf_tests {
    use super::*;
    use crate::{
        credentials::{load_config, save_config},
        load_state_for_window_with_options,
        notifications::NotificationPreferences,
        AppState, LoadStateOptions, StagedComposerStore,
    };
    use peppy_client_core::{ConversationId, MessageId};
    use serde_json::json;
    use std::sync::atomic::Ordering;

    fn history_fixture(
        count: usize,
    ) -> (crate::tests::Fixture, Session, ConversationId, Vec<String>) {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = open(&fixture, &fixture.binding, &[]);
        unlock(&session, &fixture);
        let conversation = ConversationId::new();
        for index in 0..count {
            session
                .client
                .capture_incoming(IncomingSms {
                    conversation_id: Some(conversation),
                    sender_address: "+14155550100".into(),
                    body: format!("history-{index}"),
                    provider_message_id: Some(format!("history-{index}")),
                    imported: false,
                })
                .unwrap();
        }
        let ids = session
            .client
            .messages(conversation)
            .unwrap()
            .iter()
            .map(|message| message.payload.record.message_id.to_string())
            .collect();
        (fixture, session, conversation, ids)
    }

    #[test]
    fn main_window_history_valid_anchor_keeps_suffix() {
        let (_fixture, session, conversation, ids) = history_fixture(55);
        let (snapshot, _) = session
            .snapshot_conversation_only(
                &conversation.to_string(),
                Some(&ids[10]),
                crate::head(),
                None,
                NotificationPreferences::default(),
                false,
            )
            .unwrap();
        let messages = &snapshot.conversations[0].messages;
        assert_eq!(messages.len(), 45);
        assert_eq!(messages[0].id, ids[10]);
        assert_eq!(snapshot.conversations[0].has_older_messages, Some(true));
    }

    #[test]
    fn main_window_old_anchor_returns_newest_page() {
        let (_fixture, session, conversation, ids) =
            history_fixture(peppy_client_core::MAX_HISTORY_PAGE + 1);
        let (snapshot, _) = session
            .snapshot_conversation_only(
                &conversation.to_string(),
                Some(&ids[0]),
                crate::head(),
                None,
                NotificationPreferences::default(),
                false,
            )
            .unwrap();
        let messages = &snapshot.conversations[0].messages;
        assert_eq!(messages.len(), 50);
        assert_eq!(messages[0].id, ids[ids.len() - 50]);
        assert_eq!(snapshot.conversations[0].has_older_messages, Some(true));
    }

    #[test]
    fn main_window_missing_anchor_returns_newest_page() {
        let (_fixture, session, conversation, ids) = history_fixture(55);
        let (snapshot, _) = session
            .snapshot_conversation_only(
                &conversation.to_string(),
                Some(&MessageId::new().to_string()),
                crate::head(),
                None,
                NotificationPreferences::default(),
                false,
            )
            .unwrap();
        assert_eq!(snapshot.conversations[0].messages.len(), 50);
        assert_eq!(snapshot.conversations[0].messages[0].id, ids[5]);
        assert_eq!(snapshot.conversations[0].has_older_messages, Some(true));
    }

    #[test]
    fn full_snapshot_old_anchor_keeps_entire_suffix() {
        let (_fixture, session, conversation, ids) =
            history_fixture(peppy_client_core::MAX_HISTORY_PAGE + 1);
        let (snapshot, _) = session
            .snapshot(
                Some(&conversation.to_string()),
                Some(&ids[0]),
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        assert_eq!(snapshot.conversations[0].messages.len(), ids.len());
        assert_eq!(snapshot.conversations[0].messages[0].id, ids[0]);
    }

    fn prestage(
        state: &AppState,
        label: &str,
        session: Arc<Session>,
        conversation: ConversationId,
    ) -> crate::error::BridgeResult<bool> {
        let stage = crate::reserve_staged_composer(state, label).unwrap();
        state.prestage_reserved_composer_snapshot(label, session, conversation, stage)
    }

    #[test]
    fn deferred_panel_deadline_and_replacement_registration_are_independent() {
        let mut store = StagedComposerStore::default();
        let before = tokio::time::Instant::now();
        let first = store.register_panel("composer-test");
        let after = tokio::time::Instant::now();
        assert!(first.deadline >= before + crate::DEFERRED_PANEL_STATE_EVENT_TIMEOUT);
        assert!(first.deadline <= after + crate::DEFERRED_PANEL_STATE_EVENT_TIMEOUT);
        let mut replacement = store.register_panel("composer-test");
        store.remove_panel_registration("composer-test", first.id);
        assert_eq!(
            store.panel_consumed.get("composer-test").unwrap().0,
            replacement.id
        );
        assert!(matches!(
            replacement.receiver.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn stale_panel_load_does_not_signal_replacement() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let state = AppState::new(
            fixture.dir.path().to_path_buf(),
            Arc::new(fixture.store),
            noop(),
        );
        let label = "composer-test";
        let first = state.staged_composers.lock().unwrap().register_panel(label);
        let mut replacement = state.staged_composers.lock().unwrap().register_panel(label);
        crate::notify_panel_initial_load_complete(&state, label, Some(first.id));
        assert_ne!(first.id, replacement.id);
        assert!(matches!(
            replacement.receiver.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert!(state
            .staged_composers
            .lock()
            .unwrap()
            .panel_consumed
            .contains_key(label));
        crate::notify_panel_initial_load_complete(&state, label, Some(replacement.id));
        assert!(replacement.receiver.try_recv().is_ok());
    }

    #[test]
    fn window_build_reserves_before_navigation_and_releases_on_failure_or_reuse() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let state = AppState::new(
            fixture.dir.path().to_path_buf(),
            Arc::new(fixture.store),
            noop(),
        );
        let label = "composer-build";
        let ((), stage) = crate::build_with_staged_reservation(&state, label, true, || {
            assert!(state
                .staged_composers
                .lock()
                .unwrap()
                .pending
                .contains_key(label));
            Ok(())
        })
        .unwrap();
        drop(stage);
        assert!(!state
            .staged_composers
            .lock()
            .unwrap()
            .pending
            .contains_key(label));
        let failed: crate::error::BridgeResult<((), _)> =
            crate::build_with_staged_reservation(&state, label, true, || {
                Err(crate::error::BridgeError::host_state())
            });
        assert!(failed.is_err());
        assert!(!state
            .staged_composers
            .lock()
            .unwrap()
            .pending
            .contains_key(label));
        let (_, stage) = crate::build_with_staged_reservation(&state, label, false, || {
            assert!(!state
                .staged_composers
                .lock()
                .unwrap()
                .pending
                .contains_key(label));
            Ok(())
        })
        .unwrap();
        assert!(stage.is_none());
    }

    #[test]
    fn competing_failed_window_build_keeps_existing_reservation() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let state = AppState::new(
            fixture.dir.path().to_path_buf(),
            Arc::new(fixture.store),
            noop(),
        );
        let label = "composer-competing";
        let (_, first) =
            crate::build_with_staged_reservation(&state, label, true, || Ok(())).unwrap();
        let ticket = first.as_ref().unwrap().ticket;
        let failed: crate::error::BridgeResult<((), _)> =
            crate::build_with_staged_reservation(&state, label, true, || {
                Err(crate::error::BridgeError::host_state())
            });
        assert!(failed.is_err());
        assert_eq!(
            state
                .staged_composers
                .lock()
                .unwrap()
                .pending
                .get(label)
                .map(|entry| entry.0),
            Some(ticket)
        );
    }

    #[tokio::test]
    async fn prestaging_cold_media_preserves_download_demand_and_cache() {
        let Fixture {
            dir,
            store,
            binding,
            profile,
            header,
        } = fixture_at("http://127.0.0.1:9");
        let wake_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let notifier = {
            let wake_count = wake_count.clone();
            Arc::new(move || {
                wake_count.fetch_add(1, Ordering::Relaxed);
            })
        };
        let state = AppState::new(dir.path().to_path_buf(), Arc::new(store), notifier);
        state.app_locked.store(false, Ordering::Release);
        state
            .update_config(|cfg| {
                cfg.remember(&binding);
                cfg.active = Some(binding.clone());
                cfg.select_origin(&binding.origin);
            })
            .unwrap();
        let session = state.session().await.unwrap().unwrap();
        session.client.unlock(&profile, &header, PHRASE).unwrap();
        while session.client.recover_decoder_page(100).unwrap().is_some() {}
        let prefs = NotificationPreferences {
            message_banners: false,
            ..NotificationPreferences::default()
        };
        session.client.set_notification_preferences(prefs).unwrap();
        let source = dir.path().join("cold-stage.png");
        std::fs::write(&source, sample_png(2, 2)).unwrap();
        let attachment = session.prepare_attachment(&source).unwrap();
        let id = attachment.id.parse().unwrap();
        session.invalidate_cached_attachment(&id);
        let acquisition = session
            .client
            .begin_mms_acquisition(MmsAcquisitionInput {
                source: MmsSource {
                    source_generation: "staging-test".into(),
                    subscription_id: "sim-1".into(),
                    provider_message_id: "stage-cold-media".into(),
                    provider_thread_id: Some("stage-cold-thread".into()),
                },
                direction: Direction::Incoming,
                sender_address: Some("+12025550123".into()),
                recipients: vec![],
                subject: None,
                body: "image".into(),
                imported: false,
                observed_at_ms: 1,
                provider_read: None,
                transaction_id: None,
            })
            .unwrap();
        session
            .client
            .set_mms_acquisition_part(&acquisition.acquisition_id, "part-0", id)
            .unwrap();
        let conversation = session
            .client
            .complete_mms_acquisition(&acquisition.acquisition_id)
            .unwrap()
            .conversation_id;
        session.client.test_make_downloaded_attachment(id).unwrap();
        let before = session.client.test_attachment_cache_state(id).unwrap();
        let plaintext_dir = session
            .data_dir
            .join("client.sqlcipher.media")
            .join("plain");
        let plaintext_before = std::fs::read_dir(&plaintext_dir).unwrap().count();
        let label = format!("composer-{conversation}");
        assert!(prestage(&state, &label, session.clone(), conversation).unwrap());
        let failed: crate::error::BridgeResult<((), _)> =
            crate::build_with_staged_reservation(&state, &label, true, || {
                Err(crate::error::BridgeError::host_state())
            });
        assert!(failed.is_err());
        assert_eq!(state.staged_composer_snapshot_count(), 1);
        assert_eq!(
            session.client.test_attachment_cache_state(id).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read_dir(&plaintext_dir).unwrap().count(),
            plaintext_before
        );
        let staged = state
            .take_staged_composer_snapshot(&label, &session, conversation)
            .await
            .unwrap();
        assert!(staged.0.conversations[0].messages[0].attachments[0]
            .preview_url
            .is_none());
        let before_wake = wake_count.load(Ordering::Relaxed);
        assert!(session.schedule_deferred_follow_up(staged.1));
        assert!(!session.schedule_deferred_follow_up(staged.1));
        session.notify_deferred_follow_up();
        assert_eq!(wake_count.load(Ordering::Relaxed), before_wake + 1);
        let foreground = session
            .snapshot_scoped(
                &conversation.to_string(),
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        assert!(foreground.0.conversations[0].messages[0].attachments[0]
            .preview_url
            .is_some());
    }

    #[test]
    fn missing_history_anchor_falls_back_to_initial_history_page() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, PHRASE)
            .unwrap();

        let conversation = ConversationId::new();
        for index in 0..55 {
            session
                .client
                .capture_incoming(IncomingSms {
                    conversation_id: Some(conversation),
                    sender_address: "+14155550100".into(),
                    body: format!("msg-{index}"),
                    provider_message_id: Some(format!("provider-{index}")),
                    imported: false,
                })
                .unwrap();
        }
        let conv_str = conversation.to_string();
        let missing_anchor = MessageId::new().to_string();

        let (full, _) = session
            .snapshot(
                Some(&conv_str),
                Some(&missing_anchor),
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .expect("full snapshot must fall back cleanly on missing history anchor");
        assert_eq!(full.conversations[0].messages.len(), 50);
        assert_eq!(full.conversations[0].has_older_messages, Some(true));

        let (scoped, _) = session
            .snapshot_scoped(
                &conv_str,
                Some(&missing_anchor),
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .expect("scoped snapshot must fall back cleanly on missing history anchor");
        assert_eq!(scoped.conversations.len(), 1);
        assert_eq!(scoped.conversations[0].messages.len(), 50);
        assert_eq!(scoped.conversations[0].has_older_messages, Some(true));
    }

    #[test]
    fn scoped_snapshot_omits_global_books_sync_and_notifications() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, PHRASE)
            .unwrap();
        session
            .client
            .set_server_compaction_state(true, true)
            .unwrap();

        let book = json!({
            "id": "book-scoped",
            "owner_device_id": fixture.binding.device_id,
            "generation": "1",
            "state": "active",
            "capabilities": {"read": true, "write": false},
            "accounts": [],
            "policy": {"remote_edits": "off", "large_delete_requires_approval": true}
        });
        let contact_a = json!({
            "id": "c-a",
            "book_id": "book-scoped",
            "display_name": "Alice Active",
            "phones": [{"id": "p-a", "label": "mobile", "value": "+14155550111"}],
            "provenance": {"source_id": "native:a", "read_only": true}
        });
        let contact_b = json!({
            "id": "c-b",
            "book_id": "book-scoped",
            "display_name": "Bob Unrelated",
            "phones": [{"id": "p-b", "label": "mobile", "value": "+14155550222"}],
            "provenance": {"source_id": "native:b", "read_only": true}
        });
        session
            .client
            .capture_contact_book(
                &json!({"schema_version": 1, "book": book, "contacts": [contact_a, contact_b]})
                    .to_string(),
            )
            .unwrap();

        let conv_a = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+14155550111".into(),
                body: "hello from alice".into(),
                provider_message_id: Some("p-alice".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id
            .to_string();
        session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+14155550222".into(),
                body: "hello from bob".into(),
                provider_message_id: Some("p-bob".into()),
                imported: false,
            })
            .unwrap();

        let (scoped, _) = session
            .snapshot_scoped(
                &conv_a,
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap();
        assert_eq!(scoped.conversations.len(), 1);
        assert!(scoped.contact_books.is_none());
        assert!(scoped.contacts_pending_count.is_none());
        assert!(scoped.contact_sync.is_none());
        assert!(scoped.notifications.is_empty());
        let resolved = scoped.contact_resolution.expect("active contact resolved");
        assert_eq!(resolved["+14155550111"]["displayName"], "Alice Active");
        assert!(!resolved.contains_key("+14155550222"));
    }

    #[test]
    fn snapshot_contacts_returns_cached_avatar() {
        use std::str::FromStr;

        let fixture = fixture_at("http://127.0.0.1:9");
        let session = open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, PHRASE)
            .unwrap();
        session
            .client
            .set_server_compaction_state(true, true)
            .unwrap();

        let owner_device = DeviceId::new();
        let owner = Client::open(
            ClientConfig {
                database_path: fixture.dir.path().join("owner-avatar.db"),
                vault_id: peppy_client_core::VaultId::from_str(&fixture.binding.vault_id).unwrap(),
                device_id: owner_device,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        owner
            .unlock(&fixture.profile, &fixture.header, PHRASE)
            .unwrap();
        owner.set_server_compaction_state(true, true).unwrap();
        let photo_id =
            crate::contacts::prepare_photo(&owner, fixture.dir.path(), &sample_png(4, 4)).unwrap();
        owner
            .mark_attachment_uploaded(photo_id, &uuid::Uuid::new_v4().to_string())
            .unwrap();

        let book = json!({
            "id": "book-avatar",
            "owner_device_id": owner_device.to_string(),
            "generation": "1",
            "state": "active",
            "capabilities": {"read": true, "write": false},
            "accounts": [],
            "policy": {"remote_edits": "off", "large_delete_requires_approval": true}
        });
        let contact = json!({
            "id": "c-photo",
            "book_id": "book-avatar",
            "display_name": "Cached Photo Contact",
            "phones": [{"id": "p-1", "label": "mobile", "value": "+14155550333"}],
            "photo": {"attachment_id": photo_id.to_string()},
            "provenance": {"source_id": "native:photo", "read_only": true}
        });
        owner
            .capture_contact_book(
                &json!({"schema_version": 1, "book": book, "contacts": [contact]}).to_string(),
            )
            .unwrap();
        let transfer: serde_json::Value =
            serde_json::from_str(&owner.contact_photo_transfer_state_json().unwrap()).unwrap();
        for reg in transfer["registrations"].as_array().unwrap() {
            owner
                .acknowledge_contact_photo_reference_json(
                    &json!({
                        "schema_version": 1,
                        "envelope_id": reg["envelope_id"],
                        "attachment_id": reg["attachment_id"],
                    })
                    .to_string(),
                )
                .unwrap();
        }
        for (idx, envelope) in owner.pending_outbox().unwrap().into_iter().enumerate() {
            session
                .client
                .ingest(&envelope, Cursor(idx as u64 + 1))
                .unwrap();
        }
        session.client.apply_pending(100).unwrap();

        // The cached avatar is returned even though the photo has not been downloaded.
        session.cache_avatar(photo_id, Some("data:image/jpeg;base64,cached-hit".into()));

        let contacts =
            crate::contacts::snapshot_contacts(&session, &[("+14155550333".into(), None)]);
        let view = &contacts.resolution.expect("resolved")["+14155550333"];
        assert_eq!(view["photoDataUrl"], "data:image/jpeg;base64,cached-hit");
    }

    #[tokio::test]
    async fn main_conversation_only_projects_one_conversation_and_composer_enforces_label_scope() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = Arc::new(open(&fixture, &fixture.binding, &[]));
        session
            .client
            .unlock(&fixture.profile, &fixture.header, PHRASE)
            .unwrap();
        let state = AppState::new(
            fixture.dir.path().to_path_buf(),
            Arc::new(MemoryStore::default()),
            noop(),
        );
        state.app_locked.store(false, Ordering::Release);

        let conv_a = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+14155551001".into(),
                body: "alpha body".into(),
                provider_message_id: Some("p-a".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id
            .to_string();
        let conv_b = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+14155551002".into(),
                body: "beta secret body".into(),
                provider_message_id: Some("p-b".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id
            .to_string();
        let draft_c = session
            .save_draft(&super::input(
                "",
                "",
                "gamma secret draft",
                &["+14155551003"],
                "0",
            ))
            .unwrap();

        let (main_scoped, _) = load_state_for_window_with_options(
            &state,
            crate::tray::MAIN,
            session.clone(),
            LoadStateOptions {
                conversation_id: Some(conv_a.clone()),
                history_from_message_id: None,
                origin: None,
                preferences: NotificationPreferences::default(),
                metadata_only: false,
                conversation_only: Some(true),
            },
        )
        .await
        .unwrap();
        assert_eq!(main_scoped.conversations.len(), 1);
        assert_eq!(main_scoped.conversations[0].id, conv_a);
        assert_eq!(
            main_scoped.active_conversation_id.as_deref(),
            Some(conv_a.as_str())
        );
        let wire = serde_json::to_string(&main_scoped).unwrap();
        for forbidden in [
            conv_b.as_str(),
            draft_c.conversation_id.as_str(),
            "beta secret body",
            "gamma secret draft",
            "+14155551002",
            "+14155551003",
        ] {
            assert!(
                !wire.contains(forbidden),
                "foreign data leaked into main conversation_only snapshot: {forbidden}"
            );
        }

        // Main conversation_only returns `"not-found"` for an unknown conversation ID.
        let unknown = ConversationId::new().to_string();
        let err = load_state_for_window_with_options(
            &state,
            crate::tray::MAIN,
            session.clone(),
            LoadStateOptions {
                conversation_id: Some(unknown),
                history_from_message_id: None,
                origin: None,
                preferences: NotificationPreferences::default(),
                metadata_only: false,
                conversation_only: Some(true),
            },
        )
        .await
        .err()
        .expect("unknown conversation must error");
        assert_eq!(err.code, "not-found");

        // Main conversation_only follows conversation_redirect on merged threads.
        let first = ConversationId::new();
        let second = ConversationId::new();
        for id in [first, second] {
            session
                .client
                .capture_incoming(IncomingSms {
                    conversation_id: Some(id),
                    sender_address: "+14155551099".into(),
                    body: "merged thread".into(),
                    provider_message_id: Some(uuid::Uuid::new_v4().to_string()),
                    imported: false,
                })
                .unwrap();
        }
        while session.client.converge_conversations(16).unwrap() {}
        let (merged_source, merged_target) = if first.to_string() < second.to_string() {
            (second.to_string(), first.to_string())
        } else {
            (first.to_string(), second.to_string())
        };
        let (redirected_snap, _) = load_state_for_window_with_options(
            &state,
            crate::tray::MAIN,
            session.clone(),
            LoadStateOptions {
                conversation_id: Some(merged_source.clone()),
                history_from_message_id: None,
                origin: None,
                preferences: NotificationPreferences::default(),
                metadata_only: false,
                conversation_only: Some(true),
            },
        )
        .await
        .unwrap();
        assert_eq!(redirected_snap.conversations.len(), 1);
        assert_eq!(redirected_snap.conversations[0].id, merged_target);
        assert_eq!(
            serde_json::to_value(&redirected_snap.requested_redirect).unwrap(),
            json!({"from": merged_source, "to": merged_target})
        );

        // Composer-{A} with conversation_id: Some(B) and conversation_only: Some(true)
        // MUST still refuse B with `"window-context"`!
        let composer_a = format!("composer-{conv_a}");
        let scope_err = load_state_for_window_with_options(
            &state,
            &composer_a,
            session.clone(),
            LoadStateOptions {
                conversation_id: Some(conv_b.clone()),
                history_from_message_id: None,
                origin: None,
                preferences: NotificationPreferences::default(),
                metadata_only: false,
                conversation_only: Some(true),
            },
        )
        .await
        .err()
        .expect("composer-A must reject foreign conversation B");
        assert_eq!(scope_err.code, "window-context");

        // Composer-{A} with conversation_only: Some(false) still enforces A's 1-conversation scope!
        let (composer_snap, _) = load_state_for_window_with_options(
            &state,
            &composer_a,
            session,
            LoadStateOptions {
                conversation_id: Some(conv_a.clone()),
                history_from_message_id: None,
                origin: None,
                preferences: NotificationPreferences::default(),
                metadata_only: false,
                conversation_only: Some(false),
            },
        )
        .await
        .unwrap();
        assert_eq!(composer_snap.conversations.len(), 1);
        assert_eq!(composer_snap.conversations[0].id, conv_a);
    }

    #[test]
    fn app_state_config_cache_hits_memory_and_tracks_disk_mutations() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let state = AppState::new(
            fixture.dir.path().to_path_buf(),
            Arc::new(MemoryStore::default()),
            noop(),
        );

        assert_eq!(state.config().unwrap().origin, None);
        let hits_before = state.config_cache_hit_count();
        assert_eq!(state.config().unwrap().origin, None);
        assert_eq!(state.config_cache_hit_count(), hits_before + 1);

        state
            .update_config(|cfg| cfg.select_origin("https://one.example.test"))
            .unwrap();
        let hits_after_update = state.config_cache_hit_count();
        assert_eq!(
            state.config().unwrap().origin.as_deref(),
            Some("https://one.example.test")
        );
        assert_eq!(state.config_cache_hit_count(), hits_after_update + 1);

        // External atomic write directly to `state.config_path` must invalidate the cache!
        let mut external = load_config(&state.config_path).unwrap();
        external.select_origin("https://two.example.test");
        save_config(&state.config_path, &external).unwrap();
        assert_eq!(
            state.config().unwrap().origin.as_deref(),
            Some("https://two.example.test")
        );

        // Clearing the cache forces a fresh disk reload for external `config_lock` writers.
        let hits_before_clear = state.config_cache_hit_count();
        state.clear_cached_config();
        assert_eq!(
            state.config().unwrap().origin.as_deref(),
            Some("https://two.example.test")
        );
        assert_eq!(state.config_cache_hit_count(), hits_before_clear);
        assert_eq!(
            state.config().unwrap().origin.as_deref(),
            Some("https://two.example.test")
        );
        assert_eq!(state.config_cache_hit_count(), hits_before_clear + 1);

        // Direct removal of `server.json` must also be observed.
        std::fs::remove_file(&state.config_path).unwrap();
        assert_eq!(state.config().unwrap().origin, None);
    }

    #[tokio::test(start_paused = true)]
    async fn prestaged_composer_snapshot_consumes_once_and_purges_on_invalidation() {
        let Fixture {
            dir,
            store,
            binding,
            profile,
            header,
        } = fixture_at("http://127.0.0.1:9");
        let state = AppState::new(dir.path().to_path_buf(), Arc::new(store), noop());
        state.app_locked.store(false, Ordering::Release);
        state
            .update_config(|cfg| {
                cfg.remember(&binding);
                cfg.active = Some(binding.clone());
                cfg.select_origin(&binding.origin);
            })
            .unwrap();

        let session = state.session().await.unwrap().expect("active session");
        session.client.unlock(&profile, &header, PHRASE).unwrap();
        let conv_id = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+14155559001".into(),
                body: "prestaged message".into(),
                provider_message_id: Some("p-stage-1".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        let conv_str = conv_id.to_string();
        let label = format!("composer-{conv_id}");

        // A detached stage must not enter while an update has reserved the host.
        while session.client.recover_decoder_page(100).unwrap().is_some() {}
        let legacy_path = state.notifications.claim_path(&binding);
        let legacy = NotificationPreferences {
            message_banners: false,
            ..NotificationPreferences::default()
        };
        let legacy_bytes = serde_json::to_vec(&legacy).unwrap();
        std::fs::write(&legacy_path, &legacy_bytes).unwrap();
        let reservation = state.update_safety.reserve_now().unwrap();
        assert!(!prestage(&state, &label, session.clone(), conv_id).unwrap());
        assert!(legacy_path.exists());
        assert_eq!(std::fs::read(&legacy_path).unwrap(), legacy_bytes);
        assert!(session.client.notification_preferences().unwrap().is_none());
        drop(reservation);
        assert!(!prestage(&state, &label, session.clone(), conv_id).unwrap());
        assert!(legacy_path.exists());
        assert_eq!(std::fs::read(&legacy_path).unwrap(), legacy_bytes);
        assert!(session.client.notification_preferences().unwrap().is_none());
        session
            .notification_preferences(&state.notifications)
            .unwrap();
        let reservation = state.update_safety.reserve_now().unwrap();
        assert!(!prestage(&state, &label, session.clone(), conv_id).unwrap());
        drop(reservation);

        // A foreground claim waits for an already reserved stage and consumes it.
        let stage = crate::reserve_staged_composer(&state, &label).unwrap();
        let ticket = stage.ticket;
        load_state_for_window_with_options(
            &state,
            &label,
            session.clone(),
            LoadStateOptions {
                conversation_id: Some(conv_str.clone()),
                history_from_message_id: None,
                origin: Some(binding.origin.clone()),
                preferences: legacy.clone(),
                metadata_only: true,
                conversation_only: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            state
                .staged_composers
                .lock()
                .unwrap()
                .pending
                .get(&label)
                .unwrap()
                .0,
            ticket
        );
        let (claimed, stored) = tokio::join!(
            state.take_staged_composer_snapshot(&label, &session, conv_id),
            async {
                tokio::task::yield_now().await;
                state.prestage_reserved_composer_snapshot(&label, session.clone(), conv_id, stage)
            }
        );
        assert!(stored.unwrap());
        assert!(claimed.is_some());
        {
            let store = state.staged_composers.lock().unwrap();
            assert!(store.pending.is_empty());
            assert!(store.entries.is_empty());
        }
        let stage = crate::reserve_staged_composer(&state, &label).unwrap();
        let (claimed, stored) = tokio::join!(
            state.take_staged_composer_snapshot(&label, &session, conv_id),
            async {
                tokio::task::yield_now().await;
                state.lock_app_and_purge_staged();
                state.prestage_reserved_composer_snapshot(&label, session.clone(), conv_id, stage)
            }
        );
        assert!(claimed.is_none());
        assert!(!stored.unwrap());
        state.app_locked.store(false, Ordering::Release);
        let stage = crate::reserve_staged_composer(&state, &label).unwrap();
        state.purge_staged_composer_snapshot(&label);
        assert!(state
            .take_staged_composer_snapshot(&label, &session, conv_id)
            .await
            .is_none());
        assert!(!state
            .prestage_reserved_composer_snapshot(&label, session.clone(), conv_id, stage)
            .unwrap());
        assert_eq!(state.staged_composer_snapshot_count(), 0);

        let stage = crate::reserve_staged_composer(&state, &label).unwrap();
        assert!(state
            .take_staged_composer_snapshot(&label, &session, conv_id)
            .await
            .is_none());
        assert!(!state
            .prestage_reserved_composer_snapshot(&label, session.clone(), conv_id, stage)
            .unwrap());
        assert_eq!(state.staged_composer_snapshot_count(), 0);

        // 1. Pre-stage and consume once.
        assert!(prestage(&state, &label, session.clone(), conv_id).unwrap());
        assert_eq!(state.staged_composer_snapshot_count(), 1);

        let (consumed, deferred) = state
            .take_staged_composer_snapshot(&label, &session, conv_id)
            .await
            .unwrap();
        assert!(!session.schedule_deferred_follow_up(deferred));
        assert_eq!(consumed.conversations.len(), 1);
        assert_eq!(consumed.conversations[0].messages.len(), 1);
        assert_eq!(
            consumed.conversations[0].messages[0].body,
            "prestaged message"
        );
        assert_eq!(state.staged_composer_snapshot_count(), 0);
        assert!(matches!(
            crate::finalize_snapshot(&state, &session).await.unwrap(),
            crate::SnapshotFinalization::Publish
        ));

        // 2. `Session::notify()` immediately purges pre-staged entries so subsequent load sees new message.
        assert!(prestage(&state, &label, session.clone(), conv_id).unwrap());
        assert_eq!(state.staged_composer_snapshot_count(), 1);
        session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: Some(conv_id),
                sender_address: "+14155559001".into(),
                body: "arrived after prestage".into(),
                provider_message_id: Some("p-stage-2".into()),
                imported: false,
            })
            .unwrap();
        session.notify();
        assert_eq!(state.staged_composer_snapshot_count(), 0);
        let (fresh_after_notify, _) = load_state_for_window_with_options(
            &state,
            &label,
            session.clone(),
            LoadStateOptions {
                conversation_id: Some(conv_str.clone()),
                history_from_message_id: None,
                origin: Some(binding.origin.clone()),
                preferences: NotificationPreferences::default(),
                metadata_only: false,
                conversation_only: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(fresh_after_notify.conversations[0].messages.len(), 2);

        // 3. Vault lock / epoch advance immediately purges pre-staged entries.
        assert!(prestage(&state, &label, session.clone(), conv_id).unwrap());
        assert_eq!(state.staged_composer_snapshot_count(), 1);
        session.publish_vault_summary(crate::session::VaultSummary {
            epoch: 2,
            fingerprint: "b".repeat(64),
        });
        assert_eq!(state.staged_composer_snapshot_count(), 0);

        // 3b. Direct `activate_epoch_if_newer` invalidates pre-staged entries immediately when
        // advancing active_epoch, and does not spuriously invalidate when already at that epoch.
        let profile2 = peppy_client_core::KeyProfile::new(profile.vault_id, 2).unwrap();
        let root2 = peppy_crypto::derive_root_key(PHRASE, &profile2).unwrap();
        let header2 = peppy_crypto::create_vault_check_header(&root2, profile2.clone()).unwrap();
        session.client.unlock(&profile2, &header2, PHRASE).unwrap();
        if session.client.decoder_recovery_pending().unwrap().is_some() {
            assert!(!prestage(&state, &label, session.clone(), conv_id).unwrap());
            while session.client.recover_decoder_page(100).unwrap().is_some() {}
        }
        assert!(prestage(&state, &label, session.clone(), conv_id).unwrap());
        assert_eq!(state.staged_composer_snapshot_count(), 1);
        let gen_before_activate = session.staged_invalidation_generation();
        session.activate_epoch_if_newer(2).unwrap();
        assert_eq!(state.staged_composer_snapshot_count(), 0);
        assert_eq!(
            session.staged_invalidation_generation(),
            gen_before_activate + 1
        );
        while session.client.recover_decoder_page(100).unwrap().is_some() {}
        assert!(session.client.decoder_recovery_pending().unwrap().is_none());
        assert!(session.client.notification_preferences().unwrap().is_some());
        assert!(prestage(&state, &label, session.clone(), conv_id).unwrap());
        let gen_at_epoch_2 = session.staged_invalidation_generation();
        session.activate_epoch_if_newer(2).unwrap();
        assert_eq!(state.staged_composer_snapshot_count(), 1);
        assert_eq!(session.staged_invalidation_generation(), gen_at_epoch_2);
        state.purge_staged_composer_snapshots();

        // 4. App lock purges pre-staged entries and finalize_snapshot returns Locked.
        assert!(prestage(&state, &label, session.clone(), conv_id).unwrap());
        assert_eq!(state.staged_composer_snapshot_count(), 1);
        state.lock_app_and_purge_staged();
        assert_eq!(state.staged_composer_snapshot_count(), 0);
        assert!(matches!(
            crate::finalize_snapshot(&state, &session).await.unwrap(),
            crate::SnapshotFinalization::Locked
        ));
        state.app_locked.store(false, Ordering::Release);

        // 5. Window close purges that label's pre-staged entry.
        assert!(prestage(&state, &label, session.clone(), conv_id).unwrap());
        assert_eq!(state.staged_composer_snapshot_count(), 1);
        state.purge_staged_composer_snapshot(&label);
        assert_eq!(state.staged_composer_snapshot_count(), 0);

        // 6. 10-second TTL expiry rejects stale entry.
        assert!(prestage(&state, &label, session.clone(), conv_id).unwrap());
        state.backdate_staged_composer_snapshot(&label, std::time::Duration::from_secs(11));
        session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: Some(conv_id),
                sender_address: "+14155559001".into(),
                body: "after ttl expiry".into(),
                provider_message_id: Some("p-stage-3".into()),
                imported: false,
            })
            .unwrap();
        let (after_ttl, _) = load_state_for_window_with_options(
            &state,
            &label,
            session.clone(),
            LoadStateOptions {
                conversation_id: Some(conv_str),
                history_from_message_id: None,
                origin: Some(binding.origin.clone()),
                preferences: NotificationPreferences::default(),
                metadata_only: false,
                conversation_only: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(after_ttl.conversations[0].messages.len(), 3);

        // 7. Session retirement purges pre-staged entries and finalize_snapshot returns Empty.
        assert!(prestage(&state, &label, session.clone(), conv_id).unwrap());
        assert_eq!(state.staged_composer_snapshot_count(), 1);
        state.close_session().await;
        assert_eq!(state.staged_composer_snapshot_count(), 0);
        assert!(matches!(
            crate::finalize_snapshot(&state, &session).await.unwrap(),
            crate::SnapshotFinalization::Empty
        ));
    }
}
