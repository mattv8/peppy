use super::*;

#[test]
fn host_redirect_draft_ghost_prefers_survivor_and_missing_target_never_falls_back() {
    let source = ConversationId::new();
    let target = ConversationId::new();
    let other = ConversationId::new();
    let known = [source, other].into_iter().collect();
    let conversations = [target, other].into_iter().collect();
    assert_eq!(
        resolve_requested_conversation(Some(source), Some(target), &conversations, &known),
        (Some(target), Some(target), true)
    );
    let conversations = [other].into_iter().collect();
    assert_eq!(
        resolve_requested_conversation(Some(source), Some(target), &conversations, &known),
        (Some(source), None, false)
    );
    assert_eq!(
        resolve_requested_conversation(
            Some(ConversationId::new()),
            Some(target),
            &conversations,
            &known
        ),
        (None, None, false)
    );
    assert_eq!(
        resolve_requested_conversation(Some(ConversationId::new()), None, &conversations, &known),
        (None, None, true)
    );
}
use crate::{
    credentials::{
        parse_credential, store_credential,
        tests::{credential_json, TOKEN},
    },
    media::tests::sample_png,
    notifications::NotificationSettings,
    tests::{fixture_at, gateway, input, routed, PHRASE},
};
use peppy_client_core::IncomingSms;
use std::{collections::BTreeMap, sync::atomic::AtomicUsize};

#[test]
fn media_page_omits_existing_attachment_retention_state() {
    use peppy_client_core::{Direction, MmsAcquisitionInput, MmsSource};

    let fixture = fixture_at("http://127.0.0.1:9");
    let session = crate::tests::open(&fixture, &fixture.binding, &[]);
    crate::tests::unlock(&session, &fixture);
    let source = fixture.dir.path().join("retention-page.png");
    std::fs::write(&source, sample_png(1, 1)).unwrap();
    let attachment = session.prepare_attachment(&source).unwrap();
    let id = attachment.id.parse().unwrap();
    let acquisition = session
        .client
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "desktop-native-test".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: "retention-page".into(),
                provider_thread_id: Some("retention-page-thread".into()),
            },
            direction: Direction::Incoming,
            sender_address: Some("+12025550123".into()),
            recipients: vec![],
            subject: None,
            body: "media".into(),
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
    session
        .client
        .begin_attachment_retention_use(id, peppy_client_core::AttachmentUseKind::PendingSend)
        .unwrap();
    assert!(session.client.attachment_retention_state(id).is_ok());

    let page = session.media_page(conversation, None, 10).unwrap();
    assert_eq!(page.items.len(), 1);
    // Pins current behaviour of review finding D-26; flip this assertion when the fix is authorized.
    assert_eq!(page.items[0].attachment.remote_state, None);
    assert_eq!(page.items[0].attachment.local_available, None);
}

#[test]
fn stale_cached_epoch_stays_locked_and_the_session_still_opens() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let (root, binding) = (fixture.dir.path(), &fixture.binding);
    {
        let session =
            open_session(root, &fixture.store, binding, &[], crate::tests::noop()).unwrap();
        crate::tests::unlock(&session, &fixture);
        let cache = session.client.export_native_key_cache(1).unwrap();
        fixture
            .store
            .set(&binding.key_cache_account(1), cache.native_storage_bytes())
            .unwrap();
    }
    // The server's floor moves above the cached epoch 1.
    let anchored = serde_json::json!({
        "version": 2,
        "origin": binding.origin,
        "vaultId": binding.vault_id,
        "deviceId": binding.device_id,
        "deviceToken": TOKEN,
        "epochFloor": 2,
        "profileFingerprint": "a".repeat(64),
    })
    .to_string();
    let (_, anchor) = crate::credentials::parse_anchored_import(anchored.as_bytes()).unwrap();
    let key = fixture
        .store
        .get(&binding.db_key_account())
        .unwrap()
        .unwrap();
    crate::credentials::apply_epoch_anchor(
        binding,
        &binding.database_path(root),
        &key,
        anchor.as_ref().unwrap(),
    )
    .unwrap();

    let session = open_session(root, &fixture.store, binding, &[1], crate::tests::noop())
        .expect("a stale cached epoch must leave that epoch locked, not fail the session");
    assert!(session
        .client
        .key_status()
        .unwrap()
        .unlocked_epochs
        .is_empty());
}

fn replay_page_error(session: &Session) -> BridgeResult<()> {
    let _page = session.replay_page_in_flight();
    assert!(session.catching_up().unwrap());
    Err(BridgeError::host_state())
}

#[test]
fn replay_page_error_clears_the_catch_up_guard_and_wakes() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let wakes = Arc::new(AtomicUsize::new(0));
    let session = open_session(fixture.dir.path(), &fixture.store, &fixture.binding, &[], {
        let wakes = wakes.clone();
        Arc::new(move || {
            wakes.fetch_add(1, Ordering::AcqRel);
        })
    })
    .unwrap();

    assert!(replay_page_error(&session).is_err());
    assert!(!session.catching_up().unwrap());
    assert_eq!(wakes.load(Ordering::Acquire), 1);
}

#[test]
fn pasted_attachment_temporary_file_is_removed_after_success_and_failure() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(|| {}),
    )
    .unwrap();
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let temporary_directory = session.data_dir.join(CORE_MEDIA_DIRECTORY).join("tmp");

    let attachment = session
        .prepare_attachment_bytes(&sample_png(2, 2), "image/png", "Pasted image")
        .unwrap();
    assert!(attachment
        .preview_url
        .as_deref()
        .is_some_and(|url| url.starts_with("data:image/png;base64,")));
    assert!(std::fs::read_dir(&temporary_directory)
        .unwrap()
        .next()
        .is_none());

    assert!(session
        .prepare_attachment_bytes(b"pixels", "invalid", "Pasted image")
        .is_err());
    assert!(std::fs::read_dir(&temporary_directory)
        .unwrap()
        .next()
        .is_none());
}

#[test]
fn pasted_attachment_temporary_file_is_removed_when_preparation_panics() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pasted-image.png");

    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _temporary = PastedAttachmentTemporary::create(&path, b"plaintext").unwrap();
        panic!("preparation panicked");
    }));

    assert!(panic.is_err());
    assert!(!path.exists());
}

#[test]
fn pasted_attachment_temporary_file_is_removed_when_write_fails() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pasted-image.png");

    let result = PastedAttachmentTemporary::create_with(&path, b"plaintext", |file, bytes| {
        std::io::Write::write_all(file, &bytes[..4])?;
        Err(std::io::Error::other("injected write failure"))
    });

    assert!(result.is_err());
    assert!(!path.exists());
}

#[test]
fn missing_draft_attachment_row_preserves_the_core_saving_state() {
    let view = missing_draft_attachment_view(
        AttachmentId::new(),
        Some(peppy_client_core::DraftAttachmentState::Saving),
    );

    assert_eq!(view.state, dto::AttachmentStateDto::Pending);
    assert_eq!(view.draft_state, Some(dto::DraftAttachmentState::Saving));
    assert_ne!(
        view.draft_state,
        Some(dto::DraftAttachmentState::Unavailable)
    );
}

#[test]
fn draft_attachment_state_labels_cover_all_variants() {
    use peppy_client_core::DraftAttachmentState::*;
    for (state, label) in [
        (Saving, dto::DraftAttachmentState::Saving),
        (Local, dto::DraftAttachmentState::Local),
        (Waiting, dto::DraftAttachmentState::Waiting),
        (Uploading, dto::DraftAttachmentState::Uploading),
        (Uploaded, dto::DraftAttachmentState::Uploaded),
        (UploadFailed, dto::DraftAttachmentState::UploadFailed),
        (Downloading, dto::DraftAttachmentState::Downloading),
        (DownloadFailed, dto::DraftAttachmentState::DownloadFailed),
        (Unavailable, dto::DraftAttachmentState::Unavailable),
    ] {
        assert_eq!(draft_attachment_state_label(state), label);
    }
}

#[test]
fn discarded_draft_view_is_absent_or_not_found() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = crate::tests::open(&fixture, &fixture.binding, &[]);
    crate::tests::unlock(&session, &fixture);
    let saved = session
        .save_draft(&input("new", "", "text", &[], "0"))
        .unwrap();
    let draft_id = saved.id.parse().unwrap();
    let stale = session.client.compose_draft(draft_id).unwrap().unwrap();
    session
        .client
        .apply_draft_changes(
            vec![peppy_client_core::RemoteDraftChange::Terminal {
                draft_id,
                reason: peppy_client_core::DraftTerminalReasonCore::Discarded,
                command_id: None,
            }],
            "1",
        )
        .unwrap();
    assert!(matches!(session.draft_view_if_present(&stale), Ok(None)));
    assert_eq!(session.draft_view(&stale).unwrap_err().code, "not-found");
}

#[test]
fn draft_view_serializes_waiting_and_missing_state() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(|| {}),
    )
    .unwrap();
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let attachment = session
        .prepare_attachment_bytes(&sample_png(2, 2), "image/png", "image")
        .unwrap();
    let draft = session.client.recipientless_compose_draft().unwrap();
    let mut draft_input = input(
        &draft.draft_id.to_string(),
        &draft.conversation_id.to_string(),
        "image",
        &[],
        &draft.revision.to_string(),
    );
    draft_input.attachment_ids = vec![attachment.id.clone()];
    let saved = session.save_draft(&draft_input).unwrap();
    let extra = session
        .prepare_attachment_bytes(&sample_png(2, 2), "image/png", "extra")
        .unwrap();
    let mut draft = session
        .client
        .compose_draft(saved.id.parse().unwrap())
        .unwrap()
        .unwrap();
    draft.attachment_ids.push(extra.id.parse().unwrap());
    let value = serde_json::to_value(session.draft_view(&draft).unwrap()).unwrap();
    assert_eq!(value["attachments"][0]["draftState"], "waiting");
    assert!(value["attachments"][1].get("draftState").is_none());
}

#[test]
fn retry_attachment_clears_the_core_draft_failure() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(|| {}),
    )
    .unwrap();
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let source = fixture.dir.path().join("draft-image.png");
    std::fs::write(&source, sample_png(2, 2)).unwrap();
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
    let saved = session.save_draft(&draft_input).unwrap();
    let id = attachment.id.parse().unwrap();
    session
        .client
        .record_draft_attachment_transfer_failure(
            id,
            peppy_client_core::DraftTransferDirection::Upload,
        )
        .unwrap();
    session
        .transfer_errors
        .lock()
        .unwrap()
        .insert(id, "upload failed".into());

    session.retry_attachment(&attachment.id).unwrap();

    assert!(session.transfer_errors.lock().unwrap().get(&id).is_none());
    assert_ne!(
        session
            .client
            .draft_attachment_states(saved.id.parse().unwrap())
            .unwrap()[0]
            .1,
        peppy_client_core::DraftAttachmentState::UploadFailed
    );
}

#[test]
fn notification_preferences_adopt_once_then_follow_core() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(|| {}),
    )
    .unwrap();
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let legacy = NotificationPreferences {
        preview: peppy_desktop_api::Preview::Hidden,
        ..NotificationPreferences::default()
    };
    std::fs::write(
        fixture.dir.path().join("notification-preferences.json"),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();
    let settings = NotificationSettings::load(fixture.dir.path());

    assert_eq!(
        session.notification_preferences(&settings).unwrap(),
        NotificationPreferences::default()
    );
    assert!(fixture
        .dir
        .path()
        .join("notification-preferences.json")
        .exists());
    crate::tests::finish_decoder_recovery(&session);
    assert_eq!(session.notification_preferences(&settings).unwrap(), legacy);
    assert!(!fixture
        .dir
        .path()
        .join("notification-preferences.json")
        .exists());
    assert!(!settings.claim_path(&session.binding).exists());

    let remote = NotificationPreferences {
        message_banners: false,
        ..NotificationPreferences::default()
    };
    session
        .client
        .set_notification_preferences(remote.clone())
        .unwrap();
    assert_eq!(session.notification_preferences(&settings).unwrap(), remote);
}

#[test]
fn creating_a_new_binding_database_preserves_the_old_database() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let old_binding = fixture.binding.clone();
    drop(
        open_session(
            fixture.dir.path(),
            &fixture.store,
            &old_binding,
            &[],
            Arc::new(|| {}),
        )
        .unwrap(),
    );
    let old_database = old_binding.database_path(fixture.dir.path());
    let old_bytes = std::fs::read(&old_database).unwrap();

    let new_credential = parse_credential(&credential_json(
        "http://127.0.0.1:9",
        &old_binding.vault_id,
        &uuid::Uuid::new_v4().to_string(),
        TOKEN,
    ))
    .unwrap();
    let new_binding = new_credential.binding();
    store_credential(&fixture.store, &new_credential).unwrap();
    drop(
        open_session(
            fixture.dir.path(),
            &fixture.store,
            &new_binding,
            &[],
            Arc::new(|| {}),
        )
        .unwrap(),
    );

    assert_eq!(std::fs::read(old_database).unwrap(), old_bytes);
    assert!(new_binding.database_path(fixture.dir.path()).exists());
}

#[test]
fn locked_snapshot_uses_safe_default_while_banner_delivery_is_withheld() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(|| {}),
    )
    .unwrap();
    std::fs::write(
        fixture.dir.path().join("notification-preferences.json"),
        br#"{"messageBanners":true,"mirroredBanners":true,"preview":"hidden"}"#,
    )
    .unwrap();
    let settings = NotificationSettings::load(fixture.dir.path());

    assert_eq!(
        session.notification_preferences(&settings).unwrap(),
        NotificationPreferences::default()
    );
    assert!(session
        .delivery_notification_preferences(&settings)
        .is_err());
}

#[cfg(unix)]
#[test]
fn established_core_preferences_survive_legacy_cleanup_failure() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(|| {}),
    )
    .unwrap();
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    crate::tests::finish_decoder_recovery(&session);
    let established = NotificationPreferences {
        preview: peppy_desktop_api::Preview::Hidden,
        ..NotificationPreferences::default()
    };
    session
        .client
        .set_notification_preferences(established.clone())
        .unwrap();
    let settings = NotificationSettings::load(fixture.dir.path());
    let claim = settings.claim_path(&session.binding);
    std::fs::write(&claim, serde_json::to_vec(&established).unwrap()).unwrap();
    let claim_parent = claim.parent().unwrap();
    std::fs::set_permissions(claim_parent, std::fs::Permissions::from_mode(0o500)).unwrap();

    assert_eq!(
        session.notification_preferences(&settings).unwrap(),
        established
    );
    assert_eq!(
        session
            .delivery_notification_preferences(&settings)
            .unwrap(),
        established
    );

    std::fs::set_permissions(claim_parent, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn encryption_state_preserves_snapshot_precedence() {
    let unlocked = peppy_client_core::KeyStatus {
        active_epoch: Some(4),
        unlocked_epochs: vec![4],
    };
    let vault = VaultSummary {
        epoch: 4,
        fingerprint: "fingerprint".into(),
    };
    assert_eq!(
        encryption_state(false, Some(&vault), &unlocked),
        (
            EncryptionState::Unlocked {
                profile_fingerprint: Some("fingerprint".into()),
            },
            true,
        )
    );
    assert_eq!(
        encryption_state(true, Some(&vault), &unlocked).0,
        EncryptionState::Mismatch
    );
    assert_eq!(
        encryption_state(
            false,
            Some(&VaultSummary {
                epoch: 5,
                fingerprint: "new".into(),
            }),
            &unlocked,
        )
        .0,
        EncryptionState::Locked
    );
    assert_eq!(
        encryption_state(
            false,
            Some(&vault),
            &peppy_client_core::KeyStatus {
                active_epoch: None,
                unlocked_epochs: vec![4],
            },
        )
        .0,
        EncryptionState::Locked
    );
}

#[test]
fn snapshots_omit_tone_overrides_until_the_active_epoch_is_unlocked() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(|| {}),
    )
    .unwrap();
    assert!(session
        .snapshot(
            None,
            None,
            crate::head(),
            None,
            NotificationPreferences::default(),
        )
        .unwrap()
        .0
        .tone_overrides
        .is_none());

    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    crate::tests::finish_decoder_recovery(&session);
    session
        .client
        .set_conversation_tone("contact:+15555550100", Some(60))
        .unwrap();
    assert_eq!(
        session
            .snapshot(
                None,
                None,
                crate::head(),
                None,
                NotificationPreferences::default(),
            )
            .unwrap()
            .0
            .tone_overrides,
        Some(BTreeMap::from([("contact:+15555550100".into(), 60)]))
    );

    drop(session);
    let locked = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(|| {}),
    )
    .unwrap();
    assert!(locked
        .snapshot(
            None,
            None,
            crate::head(),
            None,
            NotificationPreferences::default(),
        )
        .unwrap()
        .0
        .tone_overrides
        .is_none());
}

#[test]
fn cached_gateways_never_restore_live_presence() {
    let gateway: GatewayView = serde_json::from_value(serde_json::json!({
        "id": "phone", "name": "Pixel", "simId": "sim", "online": true,
        "simulated": false, "supportsSms": true, "supportsMms": true,
        "availability": "offline", "lastSeenAgeSeconds": 12,
        "presence": { "state": "connected", "last_seen_age_seconds": 12 },
        "wakeRoute": true
    }))
    .unwrap();
    let cached = sanitize_cached_gateways(vec![gateway]);
    assert_eq!(
        cached[0].availability,
        peppy_desktop_api::GatewayAvailability::Unknown
    );
    assert_eq!(cached[0].last_seen_age_seconds, None);
    assert_eq!(cached[0].presence, None);
    assert!(!cached[0].online);
}

#[test]
fn mark_seen_scoped_notifies_once_when_messages_change() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let count = Arc::new(AtomicUsize::new(0));
    let notifier_count = count.clone();
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(move || {
            notifier_count.fetch_add(1, Ordering::Relaxed);
        }),
    )
    .unwrap();
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let draft = session
        .save_draft(
            &serde_json::from_value(serde_json::json!({
                "id": "mark-seen-draft", "conversationId": "", "text": "",
                "recipientIds": ["+15555550100"], "attachmentIds": [], "expectedRevision": "0"
            }))
            .unwrap(),
        )
        .unwrap();
    let conversation = ConversationId::from_str(&draft.conversation_id).unwrap();
    count.store(0, Ordering::Relaxed);
    let captured = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: Some(conversation),
            sender_address: "+15555550100".into(),
            body: "unread".into(),
            provider_message_id: Some("mark-seen-notify".into()),
            imported: false,
        })
        .unwrap();
    assert_eq!(captured.conversation_id, conversation);
    let id = session.client.messages(conversation).unwrap()[0]
        .payload
        .record
        .message_id
        .to_string();

    session.mark_seen_scoped(&[id], Some(conversation)).unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 1);
}

#[test]
fn mark_read_through_marks_earlier_unread_and_notifies_once() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let count = Arc::new(AtomicUsize::new(0));
    let notifier_count = count.clone();
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(move || {
            notifier_count.fetch_add(1, Ordering::Relaxed);
        }),
    )
    .unwrap();
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let captured: Vec<_> = ["earlier", "banner", "later"]
        .into_iter()
        .map(|body| {
            session
                .client
                .capture_incoming(IncomingSms {
                    conversation_id: None,
                    sender_address: "+15555550100".into(),
                    body: body.into(),
                    provider_message_id: Some(format!("mark-through-{body}")),
                    imported: false,
                })
                .unwrap()
        })
        .collect();
    count.store(0, Ordering::Relaxed);

    assert_eq!(
        session.mark_read_through(captured[1].message_id).unwrap(),
        2
    );
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert_eq!(
        session
            .client
            .unread_count(captured[2].conversation_id)
            .unwrap(),
        1
    );
    assert_eq!(
        session.mark_read_through(captured[1].message_id).unwrap(),
        0
    );
    assert_eq!(count.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn mark_all_read_returns_the_changed_count_and_notifies_only_when_needed() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let count = Arc::new(AtomicUsize::new(0));
    let notifier_count = count.clone();
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(move || {
            notifier_count.fetch_add(1, Ordering::Relaxed);
        }),
    )
    .unwrap();
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    for index in 0..=peppy_client_core::READ_STATE_BATCH_SIZE {
        session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: format!("+1555555010{index}"),
                body: "unread".into(),
                provider_message_id: Some(format!("mark-all-read-{index}")),
                imported: false,
            })
            .unwrap();
    }
    count.store(0, Ordering::Relaxed);

    assert_eq!(
        session.mark_all_read().unwrap(),
        (peppy_client_core::READ_STATE_BATCH_SIZE + 1).to_string()
    );
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            session.work_wake.notified()
        )
        .await
        .is_ok(),
        "a changed batch wakes the worker once"
    );
    assert_eq!(session.mark_all_read().unwrap(), "0");
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(10),
            session.work_wake.notified()
        )
        .await
        .is_err(),
        "an idempotent call must not wake the worker"
    );
}

#[tokio::test]
async fn partial_read_batch_failure_notifies_and_wakes_once_after_a_commit() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let count = Arc::new(AtomicUsize::new(0));
    let notifier_count = count.clone();
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(move || {
            notifier_count.fetch_add(1, Ordering::Relaxed);
        }),
    )
    .unwrap();
    let batches = vec![vec![MessageId::new()], vec![MessageId::new()]];
    let mut applied_batches = 0;

    assert_eq!(
        session.apply_read_batches(batches, |_| {
            applied_batches += 1;
            if applied_batches == 1 {
                Ok(1)
            } else {
                Err("later failure")
            }
        }),
        Err("later failure")
    );
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            session.work_wake.notified()
        )
        .await
        .is_ok(),
        "a committed first batch wakes the worker"
    );
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(10),
            session.work_wake.notified()
        )
        .await
        .is_err(),
        "a partial failure wakes the worker only once"
    );

    assert_eq!(
        session.apply_read_batches(vec![vec![MessageId::new()]], |_| {
            Err::<u64, _>("first failure")
        }),
        Err("first failure")
    );
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(10),
            session.work_wake.notified()
        )
        .await
        .is_err(),
        "a first-batch failure does not wake the worker"
    );
}

#[test]
fn snapshots_and_pages_keep_history_continuous_beyond_the_initial_window() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(|| {}),
    )
    .unwrap();
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let conversation = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550100".into(),
            body: "0".into(),
            provider_message_id: Some("history-0".into()),
            imported: false,
        })
        .unwrap()
        .conversation_id;
    for index in 1..52 {
        session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: Some(conversation),
                sender_address: "+15555550100".into(),
                body: index.to_string(),
                provider_message_id: Some(format!("history-{index}")),
                imported: false,
            })
            .unwrap();
    }
    let initial = session
        .snapshot(
            Some(&conversation.to_string()),
            None,
            crate::head(),
            None,
            NotificationPreferences::default(),
        )
        .unwrap()
        .0;
    let view = initial
        .conversations
        .iter()
        .find(|view| view.id == conversation.to_string())
        .unwrap();
    assert_eq!(view.messages.len(), INITIAL_HISTORY_MESSAGES);
    assert_eq!(view.has_older_messages, Some(true));
    let anchor = view.messages[0].id.clone();
    let page = session
        .history_page(&conversation.to_string(), &anchor)
        .unwrap();
    assert_eq!(page.messages.len(), 2);
    assert!(!page.has_more);
    let refreshed = session
        .snapshot(
            Some(&conversation.to_string()),
            Some(&anchor),
            crate::head(),
            None,
            NotificationPreferences::default(),
        )
        .unwrap()
        .0;
    assert_eq!(refreshed.conversations[0].has_older_messages, Some(true));
    assert!(session
        .history_page(&conversation.to_string(), &uuid::Uuid::new_v4().to_string())
        .is_err());
    let other = session
        .client
        .capture_incoming(IncomingSms {
            conversation_id: None,
            sender_address: "+15555550101".into(),
            body: "other".into(),
            provider_message_id: Some("history-other".into()),
            imported: false,
        })
        .unwrap();
    let other_id = session.client.messages(other.conversation_id).unwrap()[0]
        .payload
        .record
        .message_id
        .to_string();
    assert!(session
        .history_page(&conversation.to_string(), &other_id)
        .is_err());
}

#[test]
fn snapshot_preview_ids_bound_auto_hydration_to_the_newest_window() {
    let ids = (0..300)
        .map(|_| AttachmentId::from_str(&uuid::Uuid::new_v4().to_string()).unwrap())
        .collect::<Vec<_>>();
    let eligible = bounded_preview_ids(ids.iter().copied());
    assert_eq!(eligible.len(), MAX_ELIGIBLE_PREVIEWS_PER_SNAPSHOT);
    assert!(ids[..MAX_ELIGIBLE_PREVIEWS_PER_SNAPSHOT]
        .iter()
        .all(|id| eligible.contains(id)));
    assert!(ids[MAX_ELIGIBLE_PREVIEWS_PER_SNAPSHOT..]
        .iter()
        .all(|id| !eligible.contains(id)));
}

#[test]
fn bounded_cache_evicts_only_the_oldest_entry() {
    let first = AttachmentId::from_str(&uuid::Uuid::new_v4().to_string()).unwrap();
    let second = AttachmentId::from_str(&uuid::Uuid::new_v4().to_string()).unwrap();
    let third = AttachmentId::from_str(&uuid::Uuid::new_v4().to_string()).unwrap();
    let mut cache = BoundedCache::new(2);

    cache.insert(first, Some("first".into()));
    cache.insert(second, Some("second".into()));
    // Reading the oldest entry does not refresh its eviction order.
    assert_eq!(cache.get(&first), Some(Some("first".into())));
    cache.insert(third, Some("third".into()));

    assert_eq!(cache.get(&first), None);
    assert_eq!(cache.get(&second), Some(Some("second".into())));
    assert_eq!(cache.get(&third), Some(Some("third".into())));
}

#[test]
fn failed_preview_reads_are_not_cached_and_are_cooldown_bounded() {
    let id = AttachmentId::from_str(&uuid::Uuid::new_v4().to_string()).unwrap();
    let mut cache = BoundedCache::new(1);

    cache.record_failure(id);

    assert_eq!(cache.get(&id), None);
    assert!(cache.cooling_down(&id));
    cache.remove(&id);
    assert!(!cache.cooling_down(&id));
}

#[test]
fn failed_preview_cooldown_grows_and_caps_at_five_minutes() {
    let id = AttachmentId::from_str(&uuid::Uuid::new_v4().to_string()).unwrap();
    let mut cache = BoundedCache::new(1);
    for _ in 0..32 {
        cache.record_failure(id);
    }

    let retry = cache.retry_after.get(&id).unwrap();
    assert_eq!(retry.failures, 32);
    assert!(retry.after <= std::time::Instant::now() + MAX_PREVIEW_RETRY_COOLDOWN);
}

#[test]
fn preview_and_avatar_caches_are_isolated() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(|| {}),
    )
    .unwrap();
    let id = AttachmentId::from_str(&uuid::Uuid::new_v4().to_string()).unwrap();

    session.cache_preview(id, "preview".into());
    session.cache_avatar(id, Some("avatar".into()));

    assert_eq!(session.cached_preview(&id), Some(Some("preview".into())));
    assert_eq!(session.cached_avatar(&id), Some(Some("avatar".into())));
}

#[test]
fn deferred_follow_up_requires_progress_and_coalesces_concurrent_snapshots() {
    let follow_up = DeferredFollowUp::default();
    let no_progress = DeferredHydration {
        hydrated: 0,
        eligible_remain: true,
        deferred_staging: false,
    };
    let progress = DeferredHydration {
        hydrated: 1,
        eligible_remain: true,
        deferred_staging: false,
    };
    let complete = DeferredHydration {
        hydrated: 1,
        eligible_remain: false,
        deferred_staging: false,
    };

    assert!(!follow_up.schedule(no_progress));
    assert!(!follow_up.schedule(complete));
    for _ in 0..MAX_DEFERRED_FOLLOW_UPS {
        assert!(follow_up.schedule(progress));
        follow_up.consume();
    }
    assert!(!follow_up.schedule(progress));
    assert!(!follow_up.schedule(complete));
    assert!(follow_up.schedule(progress));
}

#[test]
fn snapshot_reports_preview_hydration_progress() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open_session(
        fixture.dir.path(),
        &fixture.store,
        &fixture.binding,
        &[],
        Arc::new(|| {}),
    )
    .unwrap();
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let image = fixture.dir.path().join("preview.png");
    fs::write(&image, sample_png(64, 48)).unwrap();
    let attachment = session.prepare_attachment(&image).unwrap();
    let attachment_id = AttachmentId::from_str(&attachment.id).unwrap();
    session.invalidate_cached_attachment(&attachment_id);
    let draft = session
        .save_draft(&input("", "", "", &["+15555550100"], "0"))
        .unwrap();
    let mut with_attachment = input(
        &draft.id,
        &draft.conversation_id,
        "",
        &["+15555550100"],
        &draft.revision,
    );
    with_attachment.attachment_ids = vec![attachment.id];
    let draft = session.save_draft(&with_attachment).unwrap();
    let gateway_id = uuid::Uuid::new_v4().to_string();
    session.set_status(|status| {
        status.gateways = vec![gateway(&gateway_id, true, true)];
        status.gateways_known = true;
    });
    session
        .send_draft(&routed(
            input(&draft.id, "", "", &["+15555550100"], &draft.revision),
            &gateway_id,
            "sim-1",
        ))
        .unwrap();

    let (_, hydration) = session
        .snapshot(
            Some(&draft.conversation_id),
            None,
            crate::head(),
            None,
            NotificationPreferences::default(),
        )
        .unwrap();

    assert_eq!(hydration.hydrated, 1);
}

#[tokio::test]
async fn storage_policy_removal_projects_remote_removal_and_keeps_local_copy_available() {
    use peppy_client_core::{Direction, MmsAcquisitionInput, MmsSource};
    use peppy_desktop_api::attachment_retention::RemoteAttachmentStateDto;

    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(
        open_session(
            fixture.dir.path(),
            &fixture.store,
            &fixture.binding,
            &[],
            Arc::new(|| {}),
        )
        .unwrap(),
    );
    session
        .client
        .unlock(&fixture.profile, &fixture.header, PHRASE)
        .unwrap();
    let removed_source = fixture.dir.path().join("policy-removed.png");
    let kept_source = fixture.dir.path().join("policy-kept.png");
    std::fs::write(&removed_source, sample_png(2, 2)).unwrap();
    std::fs::write(&kept_source, sample_png(3, 3)).unwrap();
    let removed = session.prepare_attachment(&removed_source).unwrap();
    let kept = session.prepare_attachment(&kept_source).unwrap();
    let removed_id: peppy_client_core::AttachmentId = removed.id.parse().unwrap();
    let kept_id: peppy_client_core::AttachmentId = kept.id.parse().unwrap();

    assert!(
        crate::sync::record_storage_policy_removal(&session, removed_id)
            .await
            .is_ok()
    );

    let acquisition = session
        .client
        .begin_mms_acquisition(MmsAcquisitionInput {
            source: MmsSource {
                source_generation: "desktop-native-test".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: "policy-projection".into(),
                provider_thread_id: Some("policy-projection-thread".into()),
            },
            direction: Direction::Incoming,
            sender_address: Some("+12025550123".into()),
            recipients: vec![],
            subject: None,
            body: "storage policy projection".into(),
            imported: false,
            observed_at_ms: 1,
            provider_read: None,
            transaction_id: None,
        })
        .unwrap();
    session
        .client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "part-0", removed_id)
        .unwrap();
    session
        .client
        .set_mms_acquisition_part(&acquisition.acquisition_id, "part-1", kept_id)
        .unwrap();
    let conversation = session
        .client
        .complete_mms_acquisition(&acquisition.acquisition_id)
        .unwrap()
        .conversation_id;

    let (snapshot, _) = session
        .snapshot(
            Some(&conversation.to_string()),
            None,
            crate::head(),
            None,
            NotificationPreferences::default(),
        )
        .unwrap();
    let projected = |id: &str| {
        snapshot
            .conversations
            .iter()
            .flat_map(|row| &row.messages)
            .flat_map(|message| &message.attachments)
            .find(|attachment| attachment.id == id)
            .unwrap()
    };

    let removed_view = projected(&removed.id);
    assert_eq!(
        removed_view.remote_state,
        Some(RemoteAttachmentStateDto::RemovedByStoragePolicy)
    );
    assert_eq!(removed_view.local_available, Some(true));
    let kept_view = projected(&kept.id);
    assert_eq!(
        kept_view.remote_state,
        Some(RemoteAttachmentStateDto::Available)
    );
    assert_eq!(kept_view.local_available, Some(true));
}
