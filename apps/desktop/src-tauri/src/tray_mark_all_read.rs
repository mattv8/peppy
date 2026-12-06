use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use tauri::{AppHandle, Manager};

use crate::{
    dialogs,
    error::{BridgeError, BridgeResult},
    session::{encryption_state, AuthorizedBatchError, EncryptionState, Session},
    tray, AppState,
};

pub(crate) fn app_lock_allows(checking: bool, storage_available: bool, app_locked: bool) -> bool {
    !checking && storage_available && !app_locked
}

#[derive(Default)]
pub(crate) struct InFlight(Arc<AtomicBool>);

pub(crate) struct InFlightGuard(Arc<AtomicBool>);

impl InFlight {
    pub(crate) fn try_acquire(&self) -> Option<InFlightGuard> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| InFlightGuard(self.0.clone()))
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct TrayProgressGuard {
    app: AppHandle,
    session_generation: String,
}

impl TrayProgressGuard {
    fn begin(app: &AppHandle, session_generation: &str) -> Self {
        let _ = tray::begin_mark_all_read_in_flight(app, session_generation);
        Self {
            app: app.clone(),
            session_generation: session_generation.to_owned(),
        }
    }
}

impl Drop for TrayProgressGuard {
    fn drop(&mut self) {
        let _ = tray::clear_mark_all_read_in_flight(&self.app, &self.session_generation);
    }
}

fn session_allows_mark_all_read_with_keys(
    session: &Session,
    keys: &peppy_client_core::KeyStatus,
    app_lock_allows: &dyn Fn() -> bool,
) -> BridgeResult<bool> {
    if !app_lock_allows() {
        return Ok(false);
    }
    if session.cancel.is_cancelled() {
        return Ok(false);
    }
    let vault = {
        let status = session
            .status
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        if status.revoked {
            return Ok(false);
        }
        status.vault.clone()
    };
    if keys.active_epoch.is_none() {
        return Ok(false);
    }
    let (encryption, _) = encryption_state(
        session.mismatch.load(Ordering::Acquire),
        vault.as_ref(),
        keys,
    );
    Ok(matches!(encryption, EncryptionState::Unlocked { .. }))
}

#[derive(Debug)]
pub(crate) enum Outcome {
    Marked(u64),
    Stale,
    Locked,
    Busy,
    Failed(BridgeError),
}

#[cfg(test)]
pub(crate) fn execute_for_session(
    session: &Session,
    app_lock_allows: impl Fn() -> bool,
) -> Outcome {
    execute_for_session_with_progress(session, app_lock_allows, || ())
}

fn execute_for_session_with_progress<P>(
    session: &Session,
    app_lock_allows: impl Fn() -> bool,
    on_authorized: impl FnOnce() -> P,
) -> Outcome {
    match session.mark_all_read_authorized(
        |keys| session_allows_mark_all_read_with_keys(session, keys, &app_lock_allows),
        on_authorized,
    ) {
        Ok(count) => Outcome::Marked(count),
        Err(AuthorizedBatchError::Unauthorized) => Outcome::Locked,
        Err(AuthorizedBatchError::Core(error)) => Outcome::Failed(error),
    }
}

#[cfg(test)]
pub(crate) async fn execute(
    state: &AppState,
    expected_generation: &str,
    app_lock_check: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Outcome {
    execute_with_progress(state, expected_generation, app_lock_check, || ()).await
}

async fn execute_with_progress<P: Send + 'static>(
    state: &AppState,
    expected_generation: &str,
    app_lock_check: Arc<dyn Fn() -> bool + Send + Sync>,
    on_authorized: impl FnOnce() -> P + Send + 'static,
) -> Outcome {
    if !state.app_lock_allows_tray_mutation() || !app_lock_check() {
        return Outcome::Locked;
    }
    let operation = match crate::admit_update_operation(state) {
        Ok(operation) => operation,
        Err(error) if error.code == "update-busy" => return Outcome::Busy,
        Err(error) => return Outcome::Failed(error),
    };
    let session = match state.session_admitted(&operation).await {
        Ok(Some(session)) => session,
        Ok(None) => return Outcome::Locked,
        Err(error) if error.code == "revoked" => return Outcome::Locked,
        Err(error) if error.code == "update-busy" => return Outcome::Busy,
        Err(error) => return Outcome::Failed(error),
    };
    if session.generation != expected_generation {
        return Outcome::Stale;
    }
    if !state.app_lock_allows_tray_mutation() || !app_lock_check() {
        return Outcome::Locked;
    }
    match crate::sync::blocking(move || {
        Ok(execute_for_session_with_progress(
            &session,
            move || app_lock_check(),
            on_authorized,
        ))
    })
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => Outcome::Failed(error),
    }
}

pub(crate) fn trigger(app: &AppHandle, session_generation: &str) {
    let state = app.state::<AppState>();
    if !state.app_lock_allows_tray_mutation() {
        tray::show_main(app);
        return;
    }
    let Some(guard) = state.mark_all_read_in_flight.try_acquire() else {
        return;
    };
    let expected_generation = session_generation.to_owned();
    let progress_app = app.clone();
    let progress_generation = expected_generation.clone();
    let check_app = app.clone();
    let app_lock_check = Arc::new(move || {
        check_app
            .state::<AppState>()
            .app_lock_allows_tray_mutation()
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _guard = guard;
        let state = app.state::<AppState>();
        match execute_with_progress(&state, &expected_generation, app_lock_check, move || {
            TrayProgressGuard::begin(&progress_app, &progress_generation)
        })
        .await
        {
            Outcome::Marked(0) | Outcome::Stale => state.notify_state(),
            Outcome::Marked(_) | Outcome::Busy => {}
            Outcome::Locked => {
                state.notify_state();
                tray::show_main(&app);
            }
            Outcome::Failed(error) => {
                state.notify_state();
                dialogs::inform(&app, "Could not mark all read", &error.message);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::VaultSummary;
    use crate::tests::{fixture_at, open, unlock};
    use peppy_client_core::{ConversationFolder, IncomingSms};

    #[test]
    fn app_store_tray_preserves_network_unread() {
        use crate::tests::network_session::{conversation, incoming, network_session};
        use peppy_client_core::{DeviceId, NetworkSeed};

        let (_fixture, mut session) = network_session();
        session.distribution = crate::distribution::Distribution::AppStore;
        let network = conversation("tray-store", "Network", 1);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(network.clone()).unwrap();
        seed.message(incoming(&network, "m1", "private", 2))
            .unwrap();
        assert!(matches!(
            execute_for_session(&session, || true),
            Outcome::Marked(0)
        ));
        assert_eq!(
            session.client.network_conversations().unwrap()[0].unread_count,
            1
        );
    }

    #[test]
    fn app_lock_gate_fails_closed() {
        for checking in [false, true] {
            for storage in [false, true] {
                for locked in [false, true] {
                    assert_eq!(
                        app_lock_allows(checking, storage, locked),
                        !checking && storage && !locked
                    );
                }
            }
        }
    }

    #[test]
    fn single_flight_releases_on_drop_and_panic() {
        let flight = InFlight::default();
        let guard = flight.try_acquire().unwrap();
        assert!(flight.try_acquire().is_none());
        drop(guard);
        assert!(std::panic::catch_unwind(|| {
            let _guard = flight.try_acquire().unwrap();
            panic!("exercise guard cleanup");
        })
        .is_err());
        assert!(flight.try_acquire().is_some());
    }

    #[test]
    fn session_gates_preserve_unread_and_unlocked_action_only_marks_inbox() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = open(&fixture, &fixture.binding, &[]);
        unlock(&session, &fixture);
        let mut ids = Vec::new();
        for index in 0..3 {
            ids.push(
                session
                    .client
                    .capture_incoming(IncomingSms {
                        conversation_id: None,
                        sender_address: format!("+1555555010{index}"),
                        body: "unread".into(),
                        provider_message_id: Some(format!("tray-{index}")),
                        imported: false,
                    })
                    .unwrap()
                    .conversation_id,
            );
        }
        session
            .client
            .set_conversation_folder(ids[1], ConversationFolder::Archived)
            .unwrap();
        session
            .client
            .set_conversation_folder(ids[2], ConversationFolder::Spam)
            .unwrap();
        session.mismatch.store(true, Ordering::Release);
        assert!(matches!(
            execute_for_session(&session, || true),
            Outcome::Locked
        ));
        session.mismatch.store(false, Ordering::Release);
        session.status.lock().unwrap().revoked = true;
        assert!(matches!(
            execute_for_session(&session, || true),
            Outcome::Locked
        ));
        session.status.lock().unwrap().revoked = false;
        let active = session.client.key_status().unwrap().active_epoch.unwrap();
        session.status.lock().unwrap().vault = Some(VaultSummary {
            epoch: active + 1,
            fingerprint: String::new(),
        });
        assert!(matches!(
            execute_for_session(&session, || true),
            Outcome::Locked
        ));
        session.status.lock().unwrap().vault = None;
        assert_eq!(session.client.unread_count(ids[0]).unwrap(), 1);
        assert!(matches!(
            execute_for_session(&session, || true),
            Outcome::Marked(1)
        ));
        assert!(matches!(
            execute_for_session(&session, || true),
            Outcome::Marked(0)
        ));
        assert_eq!(session.client.unread_count(ids[0]).unwrap(), 0);
        assert_eq!(session.client.unread_count(ids[1]).unwrap(), 1);
        assert_eq!(session.client.unread_count(ids[2]).unwrap(), 1);
    }

    #[test]
    fn locked_and_cancelled_sessions_preserve_unread() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = open(&fixture, &fixture.binding, &[]);
        unlock(&session, &fixture);
        let id = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "unread".into(),
                provider_message_id: Some("tray-locked".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        session.cancel.cancel();
        assert!(matches!(
            execute_for_session(&session, || true),
            Outcome::Locked
        ));
        assert_eq!(session.client.unread_count(id).unwrap(), 1);
        drop(session);
        let session = open(&fixture, &fixture.binding, &[]);
        assert!(matches!(
            execute_for_session(&session, || true),
            Outcome::Locked
        ));
        assert_eq!(session.client.unread_count(id).unwrap(), 1);
    }

    #[test]
    fn progress_requires_authorized_unread_messages() {
        use std::sync::atomic::AtomicUsize;
        struct Progress<'a>(&'a AtomicUsize);
        impl Drop for Progress<'_> {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = open(&fixture, &fixture.binding, &[]);
        let calls = AtomicUsize::new(0);
        let drops = AtomicUsize::new(0);
        let run = || {
            execute_for_session_with_progress(
                &session,
                || true,
                || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Progress(&drops)
                },
            )
        };
        assert!(matches!(run(), Outcome::Locked));
        unlock(&session, &fixture);
        assert!(matches!(run(), Outcome::Marked(0)));
        session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "unread".into(),
                provider_message_id: Some("progress".into()),
                imported: false,
            })
            .unwrap();
        session.set_mismatch(true);
        assert!(matches!(run(), Outcome::Locked));
        session.set_mismatch(false);
        session.set_security_status(|status| status.revoked = true);
        assert!(matches!(run(), Outcome::Locked));
        let active = session.client.key_status().unwrap().active_epoch.unwrap();
        session.set_security_status(|status| {
            status.revoked = false;
            status.vault = Some(VaultSummary {
                epoch: active + 1,
                fingerprint: String::new(),
            });
        });
        assert!(matches!(run(), Outcome::Locked));
        session.set_security_status(|status| status.vault = None);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(matches!(run(), Outcome::Marked(1)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        session.cancel_session();
        assert!(matches!(run(), Outcome::Locked));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn progress_callback_runs_with_free_authority_gate_and_batch_rechecks() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = open(&fixture, &fixture.binding, &[]);
        unlock(&session, &fixture);
        let id = session
            .client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "unread".into(),
                provider_message_id: Some("progress-ack".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        let outcome = execute_for_session_with_progress(
            &session,
            || true,
            || {
                assert!(session.try_lock_read_authority().is_ok());
                session.mark_revoked();
            },
        );
        assert!(matches!(outcome, Outcome::Locked));
        assert_eq!(session.client.unread_count(id).unwrap(), 1);
    }

    #[test]
    fn security_changes_wait_for_authorized_batch() {
        use std::sync::mpsc;
        use std::time::Duration;
        for mismatch in [false, true] {
            let fixture = fixture_at("http://127.0.0.1:9");
            let session = open(&fixture, &fixture.binding, &[]);
            unlock(&session, &fixture);
            session
                .client
                .set_decoder_recovery_mode(peppy_client_core::DecoderRecoveryMode::Inline)
                .unwrap();
            while session.client.recover_decoder_page(256).unwrap().is_some() {}
            let mut conversation = None;
            for index in 0..=peppy_client_core::READ_STATE_BATCH_SIZE {
                conversation = Some(
                    session
                        .client
                        .capture_incoming(IncomingSms {
                            conversation_id: conversation,
                            sender_address: "+15555550100".into(),
                            body: "unread".into(),
                            provider_message_id: Some(format!("gate-{index}")),
                            imported: false,
                        })
                        .unwrap()
                        .conversation_id,
                );
            }
            let active = session.client.key_status().unwrap().active_epoch.unwrap();
            std::thread::scope(|scope| {
                let (start_tx, start_rx) = mpsc::channel();
                let (attempt_tx, attempt_rx) = mpsc::channel();
                let (done_tx, done_rx) = mpsc::channel();
                let session_ref = &session;
                scope.spawn(move || {
                    start_rx.recv().unwrap();
                    attempt_tx.send(()).unwrap();
                    if mismatch {
                        session_ref.set_mismatch(true);
                    } else {
                        session_ref.set_security_status(|status| {
                            status.vault = Some(VaultSummary {
                                epoch: active + 1,
                                fingerprint: String::new(),
                            });
                        });
                    }
                    done_tx.send(()).unwrap();
                });
                let result = session.mark_all_read_authorized_with(
                    |keys| session_allows_mark_all_read_with_keys(&session, keys, &|| true),
                    || (),
                    || {},
                    |index| {
                        if index == 1 {
                            done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                        }
                    },
                    |index| {
                        if index == 0 {
                            start_tx.send(()).unwrap();
                            attempt_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                            assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
                        }
                    },
                );
                assert!(matches!(result, Err(AuthorizedBatchError::Unauthorized)));
            });
            assert_eq!(
                session.client.unread_count(conversation.unwrap()).unwrap(),
                1
            );
        }
    }

    #[tokio::test]
    async fn invalidation_before_or_between_batches_preserves_remaining_unread() {
        use std::sync::atomic::AtomicUsize;
        for between in [false, true] {
            for invalidation in 0..3 {
                let fixture = fixture_at("http://127.0.0.1:9");
                let notifications = Arc::new(AtomicUsize::new(0));
                let observed = notifications.clone();
                let session = crate::session::open_session(
                    fixture.dir.path(),
                    &fixture.store,
                    &fixture.binding,
                    &[],
                    Arc::new(move || {
                        observed.fetch_add(1, Ordering::SeqCst);
                    }),
                )
                .unwrap();
                unlock(&session, &fixture);
                session
                    .client
                    .set_decoder_recovery_mode(peppy_client_core::DecoderRecoveryMode::Inline)
                    .unwrap();
                while session.client.recover_decoder_page(256).unwrap().is_some() {}
                let mut conversation = None;
                for index in 0..=peppy_client_core::READ_STATE_BATCH_SIZE {
                    conversation = Some(
                        session
                            .client
                            .capture_incoming(IncomingSms {
                                conversation_id: conversation,
                                sender_address: "+15555550100".into(),
                                body: "unread".into(),
                                provider_message_id: Some(format!("authority-{index}")),
                                imported: false,
                            })
                            .unwrap()
                            .conversation_id,
                    );
                }
                notifications.store(0, Ordering::SeqCst);
                let app_lock = AtomicBool::new(true);
                let invalidate = || match invalidation {
                    0 => session.mark_revoked(),
                    1 => session.cancel_session(),
                    _ => app_lock.store(false, Ordering::Release),
                };
                let result = session.mark_all_read_authorized_with(
                    |keys| {
                        session_allows_mark_all_read_with_keys(&session, keys, &|| {
                            app_lock.load(Ordering::Acquire)
                        })
                    },
                    || (),
                    || {
                        if !between {
                            invalidate();
                        }
                    },
                    |index| {
                        if between && index == 1 {
                            invalidate();
                        }
                    },
                    |_| {},
                );
                assert!(matches!(result, Err(AuthorizedBatchError::Unauthorized)));
                let expected = if between {
                    1
                } else {
                    peppy_client_core::READ_STATE_BATCH_SIZE as u64 + 1
                };
                assert_eq!(
                    session.client.unread_count(conversation.unwrap()).unwrap(),
                    expected
                );
                assert_eq!(notifications.load(Ordering::SeqCst), usize::from(between));
                if between {
                    assert!(tokio::time::timeout(
                        std::time::Duration::from_millis(50),
                        session.work_wake.notified()
                    )
                    .await
                    .is_ok());
                }
            }
        }
    }

    #[test]
    fn mark_all_read_advances_inbox_network_watermarks_under_the_same_gates() {
        use crate::tests::network_session::{conversation, incoming, network_session};
        use peppy_client_core::{networks::payload::NetworkConversation, DeviceId, NetworkSeed};

        let (_fixture, session) = network_session();
        let inbox: NetworkConversation = conversation("alice", "Alice", 20);
        let spam: NetworkConversation = conversation("bob", "Bob", 21);
        let mut seed =
            NetworkSeed::register(&session.client, DeviceId::new(), vec!["whatsapp".into()])
                .unwrap();
        seed.conversation(inbox.clone()).unwrap();
        seed.conversation(spam.clone()).unwrap();
        seed.message(incoming(&inbox, "a1", "a1", 30)).unwrap();
        seed.message(incoming(&spam, "b1", "b1", 31)).unwrap();
        seed.folder(spam.conversation_id, ConversationFolder::Spam, 1)
            .unwrap();
        let unread = |id| {
            session
                .client
                .network_conversations()
                .unwrap()
                .into_iter()
                .find(|view| view.conversation_id == id)
                .unwrap()
                .unread_count
        };

        session.mismatch.store(true, Ordering::Release);
        assert!(matches!(
            execute_for_session(&session, || true),
            Outcome::Locked
        ));
        assert_eq!(
            unread(inbox.conversation_id),
            1,
            "a locked tray action moves no watermark"
        );
        session.mismatch.store(false, Ordering::Release);

        assert!(matches!(
            execute_for_session(&session, || true),
            Outcome::Marked(1)
        ));
        assert_eq!(unread(inbox.conversation_id), 0);
        assert_eq!(
            unread(spam.conversation_id),
            1,
            "spam stays unread, as carrier mark-all does"
        );
        assert!(matches!(
            execute_for_session(&session, || true),
            Outcome::Marked(0)
        ));
    }
}
