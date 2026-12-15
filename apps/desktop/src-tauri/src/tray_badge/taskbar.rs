#[cfg(windows)]
use super::{schedule_refresh, with_current_fence, AppHandle, Candidate, Manager, TrayBadge};
use super::{AppState, RefreshOutcome};
use crate::{credentials::Binding, session::Session};
use std::sync::Weak;

#[derive(Default)]
struct Publication {
    ready: bool,
    revision: u64,
    applied: Option<(u64, u64)>,
    verified_revision: Option<u64>,
    writing: bool,
    possibly_visible: bool,
    pending_clear: Option<u64>,
    #[cfg(windows)]
    source: Option<Source>,
}

#[derive(Debug, PartialEq, Eq)]
enum Write {
    Skip,
    Busy,
    Attempt(u64),
}

impl Publication {
    fn invalidate(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }

    fn request_clear(&mut self) -> bool {
        if !self.possibly_visible {
            return false;
        }
        let start = self.pending_clear.is_none();
        self.pending_clear = Some(self.invalidate());
        start
    }

    fn begin(&mut self, total: u64, clear_before: Option<u64>) -> Write {
        if !self.ready
            || self.applied == Some((self.revision, total))
            || (total == 0 && !self.possibly_visible)
            || clear_before.is_some_and(|revision| {
                self.verified_revision
                    .is_some_and(|verified| verified >= revision)
            })
        {
            return Write::Skip;
        }
        if self.writing {
            return Write::Busy;
        }
        self.writing = true;
        self.possibly_visible |= total > 0;
        Write::Attempt(self.revision)
    }

    fn finish(&mut self, revision: u64, total: u64, success: bool) {
        self.writing = false;
        // A failed write can leave the previous icon in Explorer. Keep clears retryable.
        // Keep the attempted revision even across shell invalidation. It is still the write
        // the authority check can confirm, and cannot satisfy a newer revision's repaint.
        self.applied = success.then_some((revision, total));
        if success && total == 0 {
            self.possibly_visible = false;
            self.verified_revision = None;
        }
    }

    fn confirm_authority(&mut self) {
        if let Some((revision, 1..)) = self.applied {
            self.verified_revision = Some(revision);
        }
    }
}

#[derive(Clone)]
struct Source {
    session: Weak<Session>,
    vault_epoch: Option<u32>,
}

impl Source {
    #[cfg(windows)]
    fn same_authority(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.session, &other.session) && self.vault_epoch == other.vault_epoch
    }

    fn still_available(&self) -> bool {
        self.session.upgrade().is_some_and(|session| {
            !session.cancel.is_cancelled()
                && !session.profile_mismatched()
                && session.status.try_lock().is_ok_and(|status| {
                    !status.revoked
                        && status.vault.as_ref().map(|vault| vault.epoch) == self.vault_epoch
                })
        })
    }
}

fn binding_authority(state: &AppState, binding: &Binding) -> RefreshOutcome {
    // The configured binding can change before session retirement reaches the slot.
    // Inspect the committed in-memory configuration, without file I/O on the UI thread.
    let Ok(_config) = state.config_lock.try_lock() else {
        return RefreshOutcome::Busy;
    };
    let Ok(cached) = state.cached_config.try_lock() else {
        return RefreshOutcome::Busy;
    };
    if cached
        .as_ref()
        .and_then(|cache| cache.config.active_binding())
        == Some(binding)
    {
        RefreshOutcome::Applied
    } else {
        RefreshOutcome::Stale
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::tray_badge::{taskbar_windows, windows};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Taskbar(Mutex<Publication>);

    impl Taskbar {
        fn edit<T>(&self, update: impl FnOnce(&mut Publication) -> T) -> T {
            update(&mut self.0.lock().unwrap_or_else(|error| error.into_inner()))
        }
    }

    pub(in crate::tray_badge) fn install(app: &AppHandle) {
        let Some(window) = app.get_webview_window(crate::tray::MAIN) else {
            return;
        };
        app.manage(Taskbar::default());
        let handle = app.clone();
        if let Err(error) = taskbar_windows::install(&window, move |event| {
            let taskbar = handle.state::<Taskbar>();
            taskbar.edit(|state| {
                if matches!(event, taskbar_windows::TaskbarEvent::ButtonCreated) {
                    state.ready = true;
                }
                state.invalidate();
            });
            // The subclass never performs a shell call, even if COM dispatches it reentrantly.
            if matches!(event, taskbar_windows::TaskbarEvent::VisibilityChanged) {
                let handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = on_main(&handle, |app| {
                        if main_visible(app) {
                            RefreshOutcome::Applied
                        } else {
                            request_clear(app);
                            RefreshOutcome::Applied
                        }
                    })
                    .await;
                });
            }
            schedule_refresh(&handle);
        }) {
            eprintln!(
                "peppy: could not observe Windows taskbar button ({})",
                error.code()
            );
        }
        let handle = app.clone();
        let _ = app
            .state::<AppState>()
            .taskbar_authority_changed
            .set(Arc::new(move || {
                request_clear(&handle);
                schedule_refresh(&handle);
            }));
    }

    pub(in crate::tray_badge) fn recheck_availability(app: &AppHandle) {
        let Some(taskbar) = app.try_state::<Taskbar>() else {
            return;
        };
        let source = taskbar.edit(|state| state.source.clone());
        if let Some(source) = source.filter(|source| {
            !app.state::<AppState>().app_lock_allows_tray_mutation() || !source.still_available()
        }) {
            let start = taskbar.edit(|state| {
                state
                    .source
                    .as_ref()
                    .is_some_and(|current| current.same_authority(&source))
                    && state.request_clear()
            });
            if start {
                retry_pending_clear(app);
            }
        }
    }

    pub(in crate::tray_badge) fn request_clear(app: &AppHandle) {
        let Some(taskbar) = app.try_state::<Taskbar>() else {
            return;
        };
        if taskbar.edit(Publication::request_clear) {
            retry_pending_clear(app);
        }
    }

    fn retry_pending_clear(app: &AppHandle) {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let taskbar = app.state::<Taskbar>();
            let mut previous = None;
            let mut retries = 0;
            while let Some(revision) = taskbar.edit(|state| state.pending_clear) {
                if previous != Some(revision) {
                    retries = 0;
                    previous = Some(revision);
                }
                let outcome = on_main(&app, move |app| write(app, None, Some(revision))).await;
                if matches!(outcome, RefreshOutcome::Applied)
                    || !super::super::should_retry_busy(retries)
                {
                    let replaced = taskbar.edit(|state| {
                        if state.pending_clear == Some(revision) {
                            state.pending_clear = None;
                            false
                        } else {
                            state.pending_clear.is_some()
                        }
                    });
                    if !replaced {
                        break;
                    }
                } else {
                    retries += 1;
                    tokio::time::sleep(super::super::BUSY_RETRY_DELAY).await;
                }
            }
        });
    }

    fn clear_on_main(app: &AppHandle) -> RefreshOutcome {
        let outcome = write(app, None, None);
        if !matches!(outcome, RefreshOutcome::Applied) {
            request_clear(app);
        }
        outcome
    }

    pub(in crate::tray_badge) async fn publish(
        app: &AppHandle,
        candidate: Candidate,
    ) -> RefreshOutcome {
        on_main(app, move |app| {
            let TrayBadge::Unread(1..) = candidate.badge else {
                return clear_on_main(app);
            };
            if !main_visible(app) || !app.state::<AppState>().app_lock_allows_tray_mutation() {
                return clear_on_main(app);
            }
            let before = authority(app, &candidate);
            if !matches!(before, RefreshOutcome::Applied) {
                return before;
            }
            let outcome = write(app, Some(&candidate), None);
            if !main_visible(app) || !matches!(authority(app, &candidate), RefreshOutcome::Applied)
            {
                // Explorer may have processed messages while applying the icon. An account
                // invalidated during the call must not leave its count on the button.
                clear_on_main(app);
                return RefreshOutcome::Busy;
            }
            if matches!(outcome, RefreshOutcome::Applied) {
                if let Some(taskbar) = app.try_state::<Taskbar>() {
                    taskbar.edit(Publication::confirm_authority);
                }
            }
            outcome
        })
        .await
    }

    fn main_visible(app: &AppHandle) -> bool {
        app.get_webview_window(crate::tray::MAIN)
            .is_some_and(|window| window.is_visible().unwrap_or(false))
    }

    fn authority(app: &AppHandle, candidate: &Candidate) -> RefreshOutcome {
        with_current_fence(app, candidate, || {
            let state = app.state::<AppState>();
            if !state.app_lock_allows_tray_mutation() {
                return RefreshOutcome::Stale;
            }
            candidate
                .session
                .as_ref()
                .map_or(RefreshOutcome::Stale, |session| {
                    binding_authority(&state, &session.binding)
                })
        })
    }

    async fn on_main(
        app: &AppHandle,
        run: impl FnOnce(&AppHandle) -> RefreshOutcome + Send + 'static,
    ) -> RefreshOutcome {
        let (send, receive) = tokio::sync::oneshot::channel();
        let handle = app.clone();
        if app
            .run_on_main_thread(move || {
                let _ = send.send(run(&handle));
            })
            .is_err()
        {
            return RefreshOutcome::Failed;
        }
        receive.await.unwrap_or(RefreshOutcome::Failed)
    }

    fn write(
        app: &AppHandle,
        candidate: Option<&Candidate>,
        clear_before: Option<u64>,
    ) -> RefreshOutcome {
        let (Some(taskbar), Some(window)) = (
            app.try_state::<Taskbar>(),
            app.get_webview_window(crate::tray::MAIN),
        ) else {
            return RefreshOutcome::Applied;
        };
        let total = match candidate.map(|candidate| &candidate.badge) {
            Some(TrayBadge::Unread(total)) => *total,
            _ => 0,
        };
        let revision = match taskbar.edit(|state| {
            let write = state.begin(total, clear_before);
            if matches!(write, Write::Attempt(_)) {
                if let Some(candidate) = candidate {
                    state.source = candidate.session.as_ref().map(|session| Source {
                        session: Arc::downgrade(session),
                        vault_epoch: candidate.vault_epoch,
                    });
                }
            }
            write
        }) {
            Write::Skip => return RefreshOutcome::Applied,
            Write::Busy => return RefreshOutcome::Busy,
            Write::Attempt(revision) => revision,
        };
        let result = match candidate {
            Some(candidate) => taskbar_windows::icon_size(&window).and_then(|size| {
                let pixels = windows::render_taskbar(size, &candidate.badge);
                let description = candidate.badge.tooltip();
                taskbar_windows::apply(
                    &window,
                    pixels
                        .as_deref()
                        .map(|pixels| (pixels, size, description.as_str())),
                )
            }),
            None => taskbar_windows::apply(&window, None),
        };
        taskbar.edit(|state| {
            state.finish(revision, total, result.is_ok());
            if result.is_ok() && total == 0 {
                state.source = None;
            }
        });
        if let Err(error) = result {
            eprintln!(
                "peppy: Windows taskbar badge update failed ({})",
                error.code()
            );
            RefreshOutcome::Failed
        } else {
            RefreshOutcome::Applied
        }
    }
}

#[cfg(windows)]
pub(super) use native::{install, publish, recheck_availability, request_clear};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn switching_the_active_binding_invalidates_the_badge_before_session_retirement() {
        let fixture = crate::tests::fixture();
        let state = AppState::new(
            fixture.dir.path().to_owned(),
            Arc::new(crate::secure_store::MemoryStore::default()),
            crate::tests::noop(),
        );
        state
            .update_config(|config| {
                config.remember(&fixture.binding);
                config.select_origin(&fixture.binding.origin);
            })
            .unwrap();
        assert!(matches!(
            binding_authority(&state, &fixture.binding),
            RefreshOutcome::Applied
        ));
        state
            .update_config(|config| config.select_origin("http://127.0.0.1:8"))
            .unwrap();
        assert!(matches!(
            binding_authority(&state, &fixture.binding),
            RefreshOutcome::Stale
        ));
    }

    #[test]
    fn a_revoked_session_loses_badge_authority_without_an_unread_query() {
        let fixture = crate::tests::fixture();
        let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
        let source = Source {
            session: Arc::downgrade(&session),
            vault_epoch: None,
        };
        assert!(source.still_available());
        let status = session.status.lock().unwrap();
        assert!(!source.still_available());
        drop(status);
        session.mark_revoked();
        assert!(!source.still_available());
    }

    #[test]
    fn invalidation_during_apply_is_not_acknowledged() {
        let mut state = Publication {
            ready: true,
            ..Publication::default()
        };
        assert_eq!(state.begin(4, None), Write::Attempt(0));
        state.invalidate();
        assert_eq!(state.begin(0, None), Write::Busy);
        state.finish(0, 4, true);
        assert_eq!(state.begin(4, None), Write::Attempt(1));
        state.finish(1, 4, true);
        assert_eq!(state.begin(4, None), Write::Skip);
    }

    #[test]
    fn retiring_account_does_not_clear_a_newly_verified_count() {
        let mut state = Publication {
            ready: true,
            ..Publication::default()
        };
        assert_eq!(state.begin(4, None), Write::Attempt(0));
        state.finish(0, 4, true);
        assert!(state.request_clear());
        let retired = state.pending_clear.unwrap();
        assert_eq!(state.begin(0, Some(retired)), Write::Attempt(retired));
        state.finish(retired, 0, false);
        assert_eq!(state.begin(7, None), Write::Attempt(retired));
        let repainted = state.invalidate();
        state.finish(retired, 7, true);
        state.confirm_authority();
        assert_eq!(state.begin(8, None), Write::Attempt(repainted));
        state.finish(repainted, 8, false);
        assert_eq!(state.begin(0, Some(retired)), Write::Skip);
    }

    #[test]
    fn unsuccessful_clear_can_be_retried() {
        let mut state = Publication::default();
        assert_eq!(state.begin(4, None), Write::Skip);
        state.ready = true;
        assert_eq!(state.begin(4, None), Write::Attempt(0));
        state.finish(0, 4, true);
        assert!(state.request_clear());
        assert_eq!(state.begin(0, state.pending_clear), Write::Attempt(1));
        state.finish(1, 0, false);
        assert!(!state.request_clear());
        assert_eq!(state.begin(0, state.pending_clear), Write::Attempt(2));
        state.finish(2, 0, true);
        assert_eq!(state.begin(0, None), Write::Skip);
    }
}
