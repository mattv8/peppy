//! One native session = one origin+vault+device binding, one client-core owner, one network
//! supervisor. All functions here are synchronous (they call into client-core / the filesystem)
//! and are invoked from `spawn_blocking`, never directly on an async worker or the UI thread.
use crate::{
    credentials::{ensure_database_key, prepare_data_dir, stored_credential, Binding},
    dto::{
        self, AttachmentView, ConversationView, DraftView, GatewayView, Head, HistoryPage, Snapshot,
    },
    error::{core_error, BridgeError, BridgeResult},
    media,
    net::Api,
    notifications::{NotificationPreferences, NotificationSettings, PreferenceRead},
    secure_store::SecretStore,
    sync::DownloadRetryState,
};
use peppy_client_core::networks::payload::NetworkDirection;
use peppy_client_core::{
    AttachmentId, AttachmentInfo, Client, ClientConfig, ConversationFolder, ConversationId, Cursor,
    DatabaseKey, DeviceId, DraftId, GatewayRoute, HistoryBlock, MediaCursor, MediaMetadata,
    Message, MessageId, MessageWindowRequest, NativeKeyCache, ReplayProgress, VaultId,
};
use peppy_desktop_api::compose::{self, ComposeError};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

pub type Notifier = Arc<dyn Fn() + Send + Sync>;

fn resolve_requested_conversation(
    requested: Option<ConversationId>,
    target: Option<ConversationId>,
    conversations: &HashSet<ConversationId>,
    known: &HashSet<ConversationId>,
) -> (Option<ConversationId>, Option<ConversationId>, bool) {
    let redirected = target.filter(|id| conversations.contains(id));
    let active = redirected.or_else(|| requested.filter(|id| known.contains(id)));
    (active, redirected, target.is_none() || redirected.is_some())
}

fn replay_is_behind(progress: &ReplayProgress, target: Option<Cursor>) -> bool {
    target.is_some_and(|target| progress.received_through < target)
}

fn apply_decoder_progress(
    view: &mut dto::SyncProgress,
    recovery: peppy_client_core::DecoderRecoveryProgress,
) {
    view.phase = dto::SyncProgressPhase::Updating;
    view.update_completed = Some(recovery.completed.min(recovery.total).to_string());
    view.update_total = Some(recovery.total.to_string());
}

fn history_block_fallback(
    progress: &ReplayProgress,
    target: Option<Cursor>,
    staging: Option<(u64, u64)>,
    apply_remaining: u64,
    bootstrap: bool,
) -> bool {
    staging.is_none()
        && progress.waiting_for_keys == 0
        && apply_remaining == 0
        && !bootstrap
        && !replay_is_behind(progress, target)
        && progress.processed_through < progress.received_through
}

const INITIAL_HISTORY_MESSAGES: usize = 50;
const MAX_PREVIEWS_PER_SNAPSHOT: usize = 12;
/// Per-session decoded attachment preview entries. Snapshot hydration adds at most 12 entries.
const MAX_PREVIEW_CACHE: usize = 256;
const MAX_ELIGIBLE_PREVIEWS_PER_SNAPSHOT: usize = MAX_PREVIEW_CACHE / 2;
/// The initial snapshot plus these follow-ups can cover every bounded eligible preview.
const MAX_DEFERRED_FOLLOW_UPS: usize =
    MAX_ELIGIBLE_PREVIEWS_PER_SNAPSHOT.div_ceil(MAX_PREVIEWS_PER_SNAPSHOT) - 1;
const PREVIEW_RETRY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(1);
const MAX_PREVIEW_RETRY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// Per-session decoded contact avatar entries, isolated from attachment previews.
const MAX_AVATAR_CACHE: usize = 2048;
const MAX_SEEN_IDS: usize = 1000;
pub const GATEWAYS_FILE: &str = "gateways.json";
const REVOKED_DEVICES_FILE: &str = "revoked-devices.json";
const MAX_REVOKED_DEVICES: usize = 1024;

/// Which conversations a snapshot projects: every conversation for the main window, or only the
/// requested conversation for a composer, floating panel, or `conversation_only` main-window read.
enum SnapshotScope<'a> {
    All(Option<&'a str>),
    Conversation {
        requested: &'a str,
        allow_redirect: bool,
    },
}

#[derive(Clone, Copy)]
struct ProjectionMode {
    metadata_only: bool,
    bounded_history: bool,
    cached_media_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultSummary {
    pub epoch: u32,
    pub fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncryptionState {
    Unlocked { profile_fingerprint: Option<String> },
    Locked,
    Mismatch,
}

/// Classifies encryption availability from the same inputs used by snapshots.
/// Also reports whether the active epoch is locally unlocked, independently of
/// the server's current epoch or the displayed encryption state.
pub fn encryption_state(
    mismatch: bool,
    vault: Option<&VaultSummary>,
    keys: &peppy_client_core::KeyStatus,
) -> (EncryptionState, bool) {
    let active_epoch_unlocked = keys
        .active_epoch
        .is_some_and(|epoch| keys.unlocked_epochs.contains(&epoch));
    let behind =
        matches!((vault, keys.active_epoch), (Some(vault), Some(active)) if vault.epoch > active);
    if mismatch {
        (EncryptionState::Mismatch, active_epoch_unlocked)
    } else if active_epoch_unlocked && !behind {
        (
            EncryptionState::Unlocked {
                profile_fingerprint: vault
                    .filter(|vault| Some(vault.epoch) == keys.active_epoch)
                    .map(|vault| vault.fingerprint.clone()),
            },
            active_epoch_unlocked,
        )
    } else {
        (EncryptionState::Locked, active_epoch_unlocked)
    }
}

#[derive(Default)]
pub struct NetStatus {
    /// A live WebSocket is negotiated (`ready` received).
    pub live: bool,
    pub error_code: Option<&'static str>,
    /// Last non-transport outbox/media problem, shown while otherwise connected.
    pub work_error: Option<&'static str>,
    pub revoked: bool,
    pub gateways: Vec<GatewayView>,
    pub gateways_known: bool,
    pub rcs_roster_validated: bool,
    /// Authenticated, non-revoked device IDs from the latest gateway refresh.
    pub rcs_live_roster: Vec<String>,
    pub vault: Option<VaultSummary>,
    pub device_role: Option<String>,
    pub revoked_device_ids: HashSet<String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum MirrorPhase {
    #[default]
    None,
    Staging,
    Applying,
    Bootstrap,
}

struct ProgressMirror {
    staging: Option<(u64, u64)>,
    apply_remaining: u64,
    apply_total: Option<u64>,
    bootstrap: bool,
    last_phase: MirrorPhase,
    last_notify: Option<std::time::Instant>,
}

impl Default for ProgressMirror {
    fn default() -> Self {
        Self {
            staging: None,
            apply_remaining: 0,
            apply_total: None,
            bootstrap: false,
            last_phase: MirrorPhase::None,
            last_notify: Some(std::time::Instant::now()),
        }
    }
}

impl ProgressMirror {
    fn set_apply_remaining(&mut self, remaining: u64) {
        self.apply_remaining = remaining;
        self.apply_total = if remaining == 0 {
            None
        } else {
            Some(self.apply_total.unwrap_or(0).max(remaining))
        };
    }

    fn set_staging(&mut self, staging: Option<(u64, u64)>) {
        if staging.is_some() && self.staging.is_none() {
            self.apply_total = None;
        }
        self.staging = staging;
    }

    fn phase(&self) -> MirrorPhase {
        if self.staging.is_some() {
            MirrorPhase::Staging
        } else if self.apply_remaining > 0 {
            MirrorPhase::Applying
        } else if self.bootstrap {
            MirrorPhase::Bootstrap
        } else {
            MirrorPhase::None
        }
    }
}

#[cfg(test)]
mod sync_progress_mirror_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn recovery_progress_clamps_completed() {
        let mut view = Session::sync_progress_view(
            ReplayProgress {
                received_through: Cursor(0),
                processed_through: Cursor(0),
                waiting_for_keys: 0,
            },
            None,
            Some((1, 2)),
            3,
            Some(3),
            true,
            (None, false),
        );
        apply_decoder_progress(
            &mut view,
            peppy_client_core::DecoderRecoveryProgress {
                epoch: 1,
                completed: 9,
                total: 4,
            },
        );
        let value = serde_json::to_value(view).unwrap();
        assert_eq!(value["phase"], "updating");
        assert_eq!(value["updateCompleted"], "4");
        assert_eq!(value["updateTotal"], "4");
    }

    #[test]
    fn session_unlock_defers_decoder_recovery() {
        let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
        let session = crate::tests::open_deferred(&fixture, &fixture.binding, &[]);
        crate::tests::unlock(&session, &fixture);
        assert!(session.client.decoder_recovery_pending().unwrap().is_some());
        session.set_staging_progress(Some((1, 10)), false);
        let progress = serde_json::to_value(session.sync_progress().unwrap()).unwrap();
        assert_eq!(progress["phase"], "updating");
        let snapshot = || {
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
        };
        assert!(snapshot().writes_paused);
        while session.client.recover_decoder_page(1).unwrap().is_some() {}
        assert!(!snapshot().writes_paused);
    }

    #[test]
    fn cached_open_returns_with_recovery_pending() {
        let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
        {
            let session = crate::tests::open_deferred(&fixture, &fixture.binding, &[]);
            crate::tests::unlock(&session, &fixture);
            let cache = session.client.export_native_key_cache(1).unwrap();
            fixture
                .store
                .set(
                    &fixture.binding.key_cache_account(1),
                    cache.native_storage_bytes(),
                )
                .unwrap();
        }
        let tracker = crate::launch_progress::LaunchTracker::default();
        let session = open_session_with_progress(
            fixture.dir.path(),
            &fixture.store,
            &fixture.binding,
            &[1],
            crate::tests::noop(),
            Some(&tracker),
        )
        .unwrap();
        assert!(session.client.decoder_recovery_pending().unwrap().is_some());
        assert_ne!(
            tracker.snapshot().phase,
            peppy_desktop_api::LaunchPhase::Updating
        );
    }

    #[test]
    fn drain_reports_peak_total() {
        let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
        let session = open_session(
            fixture.dir.path(),
            &fixture.store,
            &fixture.binding,
            &[],
            Arc::new(|| {}),
        )
        .unwrap();
        session.set_apply_remaining(10);
        session.set_apply_remaining(4);
        let progress = ReplayProgress {
            received_through: Cursor(0),
            processed_through: Cursor(0),
            waiting_for_keys: 0,
        };
        let mirror = session.progress_mirror.lock().unwrap();
        let view = Session::sync_progress_view(
            progress,
            None,
            None,
            mirror.apply_remaining,
            mirror.apply_total,
            false,
            (None, false),
        );
        assert_eq!(serde_json::to_value(view).unwrap()["snapshotTotal"], "10");
    }

    #[test]
    fn peak_lifecycle_resets_on_completion_and_staging() {
        let mut mirror = ProgressMirror::default();
        mirror.set_apply_remaining(10);
        mirror.set_apply_remaining(4);
        assert_eq!(mirror.apply_total, Some(10));
        mirror.set_apply_remaining(12);
        assert_eq!(mirror.apply_total, Some(12));
        mirror.set_apply_remaining(0);
        assert_eq!(mirror.apply_total, None);
        mirror.set_apply_remaining(3);
        mirror.set_staging(Some((0, 5)));
        assert_eq!(mirror.apply_total, None);
        mirror.set_staging(None);
        mirror.set_apply_remaining(2);
        assert_eq!(mirror.apply_total, Some(2));
    }

    #[test]
    fn blocked_frontier_and_precedence() {
        let progress = || ReplayProgress {
            received_through: Cursor(9),
            processed_through: Cursor(8),
            waiting_for_keys: 0,
        };
        for (block, expected) in [
            (Some(HistoryBlock::Repairing), "repairing"),
            (Some(HistoryBlock::Failed), "blocked"),
            (Some(HistoryBlock::Withheld), "current"),
            (None, "applying"),
        ] {
            let view =
                Session::sync_progress_view(progress(), None, None, 0, None, false, (block, false));
            let json = serde_json::to_value(view).unwrap();
            assert_eq!(json["phase"], expected);
            assert!(json.get("snapshotTotal").is_none());
        }
        let spent = Session::sync_progress_view(
            progress(),
            None,
            None,
            0,
            None,
            false,
            (Some(HistoryBlock::Repairing), true),
        );
        assert!(matches!(spent.phase, dto::SyncProgressPhase::Blocked));
        let phase = |progress, target, staging, remaining, bootstrap| {
            serde_json::to_value(Session::sync_progress_view(
                progress,
                target,
                staging,
                remaining,
                Some(10),
                bootstrap,
                (Some(HistoryBlock::Failed), true),
            ))
            .unwrap()["phase"]
                .clone()
        };
        assert_eq!(phase(progress(), None, Some((2, 5)), 4, true), "receiving");
        assert_eq!(
            phase(
                ReplayProgress {
                    waiting_for_keys: 1,
                    ..progress()
                },
                None,
                None,
                4,
                true
            ),
            "waitingForKeys"
        );
        assert_eq!(phase(progress(), None, None, 4, true), "applying");
        assert_eq!(phase(progress(), None, None, 0, true), "receiving");
        assert_eq!(
            phase(progress(), Some(Cursor(10)), None, 0, false),
            "receiving"
        );
        let unknown =
            Session::sync_progress_view(progress(), None, None, 4, None, false, (None, false));
        assert!(unknown.snapshot_total.is_none());
        let clamped =
            Session::sync_progress_view(progress(), None, None, 4, Some(2), false, (None, false));
        assert_eq!(clamped.snapshot_total.as_deref(), Some("4"));
    }

    #[test]
    fn history_block_probe_only_runs_for_the_fallback() {
        let progress = ReplayProgress {
            received_through: Cursor(9),
            processed_through: Cursor(8),
            waiting_for_keys: 0,
        };
        assert!(history_block_fallback(&progress, None, None, 0, false));
        assert!(!history_block_fallback(
            &progress,
            None,
            Some((0, 1)),
            0,
            false
        ));
        assert!(!history_block_fallback(&progress, None, None, 1, false));
        assert!(!history_block_fallback(&progress, None, None, 0, true));
        assert!(!history_block_fallback(
            &progress,
            Some(Cursor(10)),
            None,
            0,
            false
        ));
        assert!(!history_block_fallback(
            &ReplayProgress {
                waiting_for_keys: 1,
                ..progress
            },
            None,
            None,
            0,
            false
        ));
        assert!(!history_block_fallback(
            &ReplayProgress {
                processed_through: Cursor(9),
                ..progress
            },
            None,
            None,
            0,
            false
        ));
    }

    #[test]
    fn precedence_and_clearing() {
        let progress = || ReplayProgress {
            received_through: Cursor(0),
            processed_through: Cursor(0),
            waiting_for_keys: 1,
        };
        let view = Session::sync_progress_view(
            progress(),
            None,
            Some((2, 5)),
            4,
            Some(4),
            true,
            (None, false),
        );
        assert!(matches!(view.phase, dto::SyncProgressPhase::Receiving));
        assert_eq!(view.snapshot_remaining.as_deref(), Some("3"));
        let view =
            Session::sync_progress_view(progress(), None, None, 4, Some(4), true, (None, false));
        assert!(matches!(view.phase, dto::SyncProgressPhase::WaitingForKeys));
        let unlocked = || ReplayProgress {
            waiting_for_keys: 0,
            ..progress()
        };
        let view =
            Session::sync_progress_view(unlocked(), None, None, 4, Some(4), true, (None, false));
        assert!(matches!(view.phase, dto::SyncProgressPhase::Applying));
        assert_eq!(view.snapshot_remaining.as_deref(), Some("4"));
        let view =
            Session::sync_progress_view(unlocked(), None, None, 0, None, true, (None, false));
        assert!(matches!(view.phase, dto::SyncProgressPhase::Receiving));
        assert!(view.snapshot_remaining.is_none());
        let view =
            Session::sync_progress_view(unlocked(), None, None, 0, None, false, (None, false));
        assert!(matches!(view.phase, dto::SyncProgressPhase::Current));
    }

    #[test]
    fn notifications_throttle_counts_but_flush_phases_and_force() {
        let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
        let count = Arc::new(AtomicUsize::new(0));
        let observed = count.clone();
        let session = open_session(
            fixture.dir.path(),
            &fixture.store,
            &fixture.binding,
            &[],
            Arc::new(move || {
                observed.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .unwrap();
        session.set_staging_progress(Some((0, 5)), false);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        session.set_staging_progress(Some((1, 5)), false);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        session.notify_progress(true);
        assert_eq!(count.load(Ordering::SeqCst), 2);
        session.set_staging_progress(None, false);
        assert_eq!(count.load(Ordering::SeqCst), 3);
        session.progress_mirror.lock().unwrap().last_notify =
            Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
        session.notify_progress(false);
        assert_eq!(count.load(Ordering::SeqCst), 4);
    }
}

#[derive(Debug)]
pub(crate) enum AuthorizedBatchError {
    Unauthorized,
    Core(BridgeError),
}

/// An in-memory draft of a network conversation. It is never persisted and is cleared with the
/// session. Attachments are refused, so the draft is text plus an optional reply target.
#[derive(Clone, Debug, Default)]
struct NetworkDraft {
    id: String,
    text: String,
    revision: u64,
}

pub struct Session {
    pub(crate) distribution: crate::distribution::Distribution,
    read_authority_gate: Mutex<()>,
    /// Tears the bound plugin host down at this session's transitions (`plugins::lifecycle`).
    pub(crate) plugin_fence: crate::plugins::lifecycle::Fence,
    pub generation: String,
    pub binding: Binding,
    pub client: Client,
    pub api: Api,
    pub data_dir: PathBuf,
    pub status: Mutex<NetStatus>,
    pub(crate) gateway_refresh_sequence: std::sync::atomic::AtomicU64,
    pub(crate) gateway_refresh_state: Mutex<crate::sync::GatewayRefreshState>,
    progress_mirror: Mutex<ProgressMirror>,
    pub(crate) apply_batch_lock: tokio::sync::Mutex<()>,
    pub(crate) live_typing: crate::live_typing::LiveTypingHost,
    previews: Mutex<BoundedCache>,
    avatars: Mutex<BoundedCache>,
    pub transfer_errors: Mutex<HashMap<AttachmentId, String>>,
    pub(crate) download_retries: Mutex<HashMap<AttachmentId, DownloadRetryState>>,
    /// Wakes the outbound/media worker only (send, read state, unlock).
    pub work_wake: Notify,
    /// Wakes a pending reconnect wait (for example after unlock).
    pub reconnect_wake: Notify,
    /// Wakes the live-typing supervisor to re-evaluate its runtime context.
    pub(crate) live_context_wake: Notify,
    /// Wakes the live supervisor for an explicitly requested bounded inbound replay.
    pub replay_wake: Notify,
    pub cancel: CancellationToken,
    first_snapshot: tokio::sync::watch::Sender<bool>,
    /// Set only after this open session has completed the capability negotiation (including the
    /// explicit legacy 404/405 fallback). Producer commands must not create unclassified uses
    /// while negotiation is still retrying.
    pub attachment_retention_negotiated: AtomicBool,
    /// Capability result for this open session. Legacy fallback resolves negotiation without
    /// starting retention transport against an older server.
    pub attachment_retention_supported: AtomicBool,
    /// True after this open session has successfully advertised post-replay readiness.
    pub attachment_retention_ready_advertised: AtomicBool,
    /// Set only after this session has completed a replay, authorizing post-replay reconciliation.
    pub attachment_retention_replay_observed: AtomicBool,
    /// Fences retention I/O started before a same-session snapshot promotion.
    pub attachment_retention_epoch: std::sync::atomic::AtomicU64,
    /// Serializes host maintenance triggered by the outbound and replay workers.
    pub attachment_retention_maintenance: tokio::sync::Mutex<()>,
    /// Weak entries keep waiting operations on the same draft coordinated without retaining idle drafts.
    pub(crate) draft_push_locks: Mutex<HashMap<DraftId, Weak<tokio::sync::Mutex<()>>>>,
    pub(crate) draft_push_evidence: Mutex<HashMap<DraftId, crate::sync::DraftPushEvidence>>,
    pub(crate) draft_review_offset: std::sync::atomic::AtomicUsize,
    network_drafts: Mutex<HashMap<ConversationId, NetworkDraft>>,
    /// Bumped, under the `network_drafts` lock, whenever the drafts are cleared. A save or send
    /// admitted at an older generation is refused instead of repopulating the drafts.
    network_draft_generation: AtomicU64,
    #[cfg(test)]
    pub(crate) draft_page_wait: tokio::sync::Notify,
    /// Opt-in test signal for the send lock-wait ordering fixture; `None` keeps the production timer.
    #[cfg(test)]
    pub(crate) draft_send_wait: Option<Arc<tokio::sync::Notify>>,
    #[cfg(test)]
    pub(crate) draft_discard_wait: tokio::sync::Notify,
    /// Supervisor tasks are retained until an update restart has observed their completion.
    workers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    pub notifier: Notifier,
    pub mismatch: AtomicBool,
    /// Latest profile observed by a completed unlock attempt, guarded by read_authority_gate.
    unlock_observation: Mutex<Option<VaultSummary>>,
    /// Wakes the live loop to run a requested contact-projection repair snapshot now.
    pub repair_wake: Notify,
    /// One fenced repair snapshot per session (or per manual request) while the latch is set.
    pub repair_attempted: AtomicBool,
    /// A finished attempt has no automatic retry until rearmed by the existing gate.
    pub(crate) repair_finished: AtomicBool,
    /// Test-only: forces the named snapshot append to be refused as too large.
    #[cfg(test)]
    pub(crate) refuse_snapshot_append: Mutex<Option<crate::sync::AppendKind>>,
    /// Refused snapshot begin, shared by every snapshot path (see `sync::SnapshotTooLargeGate`).
    pub(crate) snapshot_too_large: Mutex<crate::sync::SnapshotTooLargeGate>,
    /// Replay-head requests made for owed contact-deletion members, shared by every socket and pass.
    pub(crate) replay_head_asks: Mutex<crate::sync::ReplayHeadAsks>,
    /// Prevents duplicate standalone search-index maintenance loops for one session.
    pub index_driver_running: AtomicBool,
    /// Latches completed search-index maintenance for this session.
    pub index_driver_ready: AtomicBool,
    /// Remembers an indexing observation across transient driver restarts.
    pub index_driver_saw_indexing: AtomicBool,
    /// Active history attempts and the window labels that currently observe them. The core,
    /// rather than this map, owns durable attempt state and cancellation semantics.
    history_attempts: Mutex<HashMap<uuid::Uuid, CancellationToken>>,
    history_interests: Mutex<HashMap<uuid::Uuid, HashSet<String>>>,
    history_views: Mutex<HashMap<String, uuid::Uuid>>,
    history_replay_wakes: Mutex<HashMap<uuid::Uuid, i64>>,
    /// A staged snapshot generation known to be impossible to complete; never resumed.
    pub abandoned_snapshot: Mutex<Option<u64>>,
    /// Authenticated high-water mark for the current replay round. This is transient because it
    /// describes a server replay cut rather than local durable state.
    replay_target_high_water: Mutex<Option<Cursor>>,
    replay_page_in_flight: AtomicBool,
    deferred_follow_up: DeferredFollowUp,
    staged_invalidation: AtomicU64,
    staged_purge: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

pub(crate) struct ReplayPageInFlight<'a>(&'a Session);

impl Drop for ReplayPageInFlight<'_> {
    fn drop(&mut self) {
        self.0.replay_page_in_flight.store(false, Ordering::Release);
        self.0.notify();
    }
}

struct BoundedCache {
    entries: HashMap<AttachmentId, Option<String>>,
    insertion_order: VecDeque<AttachmentId>,
    retry_after: HashMap<AttachmentId, PreviewRetry>,
    capacity: usize,
}

struct PreviewRetry {
    after: std::time::Instant,
    failures: u32,
}

impl BoundedCache {
    fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            insertion_order: VecDeque::new(),
            retry_after: HashMap::new(),
            capacity,
        }
    }

    fn get(&self, id: &AttachmentId) -> Option<Option<String>> {
        self.entries.get(id).cloned()
    }

    fn insert(&mut self, id: AttachmentId, value: Option<String>) {
        self.retry_after.remove(&id);
        if self.entries.insert(id, value).is_some() {
            return;
        }
        if self.entries.len() > self.capacity {
            if let Some(oldest) = self.insertion_order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.insertion_order.push_back(id);
    }

    fn remove(&mut self, id: &AttachmentId) {
        if self.entries.remove(id).is_some() {
            self.insertion_order.retain(|cached| cached != id);
        }
        self.retry_after.remove(id);
    }

    fn cooling_down(&mut self, id: &AttachmentId) -> bool {
        self.retry_after
            .get(id)
            .is_some_and(|retry| retry.after > std::time::Instant::now())
    }

    fn record_failure(&mut self, id: AttachmentId) {
        if !self.retry_after.contains_key(&id) && self.retry_after.len() == self.capacity {
            if let Some(evicted) = self.retry_after.keys().next().copied() {
                self.retry_after.remove(&evicted);
            }
        }
        let failures = self
            .retry_after
            .get(&id)
            .map_or(1, |retry| retry.failures.saturating_add(1));
        let multiplier = 1_u32
            .checked_shl(failures.saturating_sub(1))
            .unwrap_or(u32::MAX);
        let cooldown = PREVIEW_RETRY_COOLDOWN
            .checked_mul(multiplier)
            .unwrap_or(MAX_PREVIEW_RETRY_COOLDOWN)
            .min(MAX_PREVIEW_RETRY_COOLDOWN);
        self.retry_after.insert(
            id,
            PreviewRetry {
                after: std::time::Instant::now() + cooldown,
                failures,
            },
        );
    }
}

#[derive(Clone, Copy)]
enum PreviewSlot {
    Thumbnail,
    Original,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeferredHydration {
    pub hydrated: usize,
    pub eligible_remain: bool,
    pub deferred_staging: bool,
}

impl DeferredHydration {
    pub fn should_notify(self) -> bool {
        self.deferred_staging || (self.hydrated > 0 && self.eligible_remain)
    }
}

#[derive(Default)]
struct DeferredFollowUp {
    pending: AtomicBool,
    consecutive: std::sync::atomic::AtomicUsize,
}

impl DeferredFollowUp {
    fn consume(&self) {
        self.pending.store(false, Ordering::Release);
    }

    fn schedule(&self, hydration: DeferredHydration) -> bool {
        if !hydration.eligible_remain && !hydration.deferred_staging {
            self.reset();
            return false;
        }
        if !hydration.should_notify()
            || self.consecutive.load(Ordering::Acquire) >= MAX_DEFERRED_FOLLOW_UPS
        {
            return false;
        }
        if self
            .pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        self.consecutive.fetch_add(1, Ordering::AcqRel);
        true
    }

    fn reset(&self) {
        self.consecutive.store(0, Ordering::Release);
    }
}

fn started_sessions() -> &'static Mutex<Vec<Weak<Session>>> {
    static SESSIONS: OnceLock<Mutex<Vec<Weak<Session>>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(Vec::new()))
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Projects one chat's RCS facts for the snapshot. A failed read claims nothing, so it cannot fail
/// the snapshot for the other conversations.
/// Metadata for one row of a plugin's conversation list. It carries no message content.
pub(crate) struct PluginConversationRow {
    pub id: String,
    pub title: String,
    pub unread: u64,
    pub group: bool,
}

/// One page of plugin conversation rows and the number of conversations it was cut from.
pub(crate) struct PluginConversationPage {
    pub rows: Vec<PluginConversationRow>,
    pub total: usize,
}

/// Enriches the rows of one conversation page. The client already sliced the page in SQL, so this
/// runs once per returned item and never over the conversation list.
pub(crate) fn enrich_conversation_page<U>(
    page: &peppy_client_core::ConversationPage,
    enrich: impl FnMut(&peppy_client_core::ConversationSummary) -> BridgeResult<U>,
) -> BridgeResult<Vec<U>> {
    page.items.iter().map(enrich).collect()
}

pub(crate) fn rcs_conversation_flags(
    metadata: Result<Option<peppy_client_core::RcsConversationMetadata>, peppy_client_core::Error>,
) -> (Option<bool>, bool) {
    match metadata {
        Ok(Some(metadata)) => (metadata.rcs_encryption, metadata.rcs_history_gap),
        Ok(None) | Err(_) => (None, false),
    }
}

fn host() -> BridgeError {
    BridgeError::host_state()
}

const CORE_MEDIA_DIRECTORY: &str = "client.sqlcipher.media";

fn pasted_attachment_save_error() -> BridgeError {
    BridgeError::new("attachment-local", "The pasted image could not be saved.")
}

/// Owns the plaintext temporary file from the moment it is created until it is removed.
struct PastedAttachmentTemporary {
    /// Closed by `Drop` before removal, because Windows cannot delete a file that is still open.
    file: Option<fs::File>,
    path: PathBuf,
}

impl PastedAttachmentTemporary {
    fn create(path: &Path, bytes: &[u8]) -> BridgeResult<Self> {
        Self::create_with(path, bytes, |file, bytes| {
            std::io::Write::write_all(file, bytes)?;
            file.sync_all()
        })
    }

    /// `durable_write` is the only step tests replace, to inject write and sync failures.
    fn create_with(
        path: &Path,
        bytes: &[u8],
        durable_write: impl FnOnce(&mut fs::File, &[u8]) -> std::io::Result<()>,
    ) -> BridgeResult<Self> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(path)
            .map_err(|_| pasted_attachment_save_error())?;
        // The guard exists before any byte is written, so a failed write or sync still cleans up.
        let mut temporary = Self {
            file: Some(file),
            path: path.to_path_buf(),
        };
        let file = temporary
            .file
            .as_mut()
            .ok_or_else(pasted_attachment_save_error)?;
        durable_write(file, bytes).map_err(|_| pasted_attachment_save_error())?;
        Ok(temporary)
    }
}

impl Drop for PastedAttachmentTemporary {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

fn pasted_extension(media_type: &str) -> &'static str {
    match media_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "img",
    }
}

fn pasted_attachment_display_name(name: &str, media_type: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = if name.is_empty() {
        "pasted-image"
    } else {
        name
    };
    if Path::new(name).extension().is_some() {
        name.into()
    } else {
        format!("{name}.{}", pasted_extension(media_type))
    }
}

fn draft_attachment_state_label(
    state: peppy_client_core::DraftAttachmentState,
) -> dto::DraftAttachmentState {
    match state {
        peppy_client_core::DraftAttachmentState::Saving => dto::DraftAttachmentState::Saving,
        peppy_client_core::DraftAttachmentState::Local => dto::DraftAttachmentState::Local,
        peppy_client_core::DraftAttachmentState::Waiting => dto::DraftAttachmentState::Waiting,
        peppy_client_core::DraftAttachmentState::Uploading => dto::DraftAttachmentState::Uploading,
        peppy_client_core::DraftAttachmentState::Uploaded => dto::DraftAttachmentState::Uploaded,
        peppy_client_core::DraftAttachmentState::UploadFailed => {
            dto::DraftAttachmentState::UploadFailed
        }
        peppy_client_core::DraftAttachmentState::Downloading => {
            dto::DraftAttachmentState::Downloading
        }
        peppy_client_core::DraftAttachmentState::DownloadFailed => {
            dto::DraftAttachmentState::DownloadFailed
        }
        peppy_client_core::DraftAttachmentState::Unavailable => {
            dto::DraftAttachmentState::Unavailable
        }
    }
}

pub(crate) fn missing_draft_attachment_view(
    id: AttachmentId,
    state: Option<peppy_client_core::DraftAttachmentState>,
) -> AttachmentView {
    AttachmentView {
        id: id.to_string(),
        name: "Attachment".into(),
        media_type: "application/octet-stream".into(),
        byte_size: 0,
        state: dto::AttachmentStateDto::Pending,
        error: None,
        preview_url: None,
        transfer: None,
        retryable: None,
        media_hold: None,
        media_meta: None,
        remote_state: None,
        local_available: None,
        draft_state: state.map(draft_attachment_state_label),
        index: None,
        rcs_state: None,
        rcs_send_status: None,
    }
}

/// Opens (or re-attaches to) the binding's database with its existing protected key, and
/// restores cached purpose keys without a passphrase when their integrity check passes.
#[cfg(test)]
pub fn open_session(
    root: &Path,
    store: &dyn SecretStore,
    binding: &Binding,
    cached_epochs: &[u32],
    notifier: Notifier,
) -> BridgeResult<Session> {
    open_session_with_progress(root, store, binding, cached_epochs, notifier, None)
}

pub(crate) fn open_session_with_progress(
    root: &Path,
    store: &dyn SecretStore,
    binding: &Binding,
    cached_epochs: &[u32],
    notifier: Notifier,
    progress: Option<&crate::launch_progress::LaunchTracker>,
) -> BridgeResult<Session> {
    if let Some(progress) = progress {
        progress.enter(peppy_desktop_api::LaunchPhase::Unlocking);
    }
    let credential = stored_credential(store, binding)?.ok_or_else(BridgeError::no_session)?;
    let data_dir = prepare_data_dir(root, binding)?;
    let database = binding.database_path(root);
    let key = ensure_database_key(store, binding, &database)?;
    let config = ClientConfig {
        database_path: database,
        vault_id: VaultId::from_str(&binding.vault_id).map_err(|_| host())?,
        device_id: DeviceId::from_str(&binding.device_id).map_err(|_| host())?,
    };
    if let Some(progress) = progress {
        progress.enter(peppy_desktop_api::LaunchPhase::Opening);
    }
    let client =
        Client::open(config, DatabaseKey::new(&key).map_err(core_error)?).map_err(core_error)?;
    client
        .set_decoder_recovery_mode(peppy_client_core::DecoderRecoveryMode::Deferred)
        .map_err(core_error)?;
    for epoch in cached_epochs {
        if let Some(bytes) = store.get(&binding.key_cache_account(*epoch))? {
            let cache = NativeKeyCache::from_native_storage(bytes.to_vec());
            match client.import_native_key_cache(&cache) {
                // A stale or unverifiable cache simply leaves this epoch locked; the user unlocks
                // at or above the anchor floor.
                Ok(())
                | Err(
                    peppy_client_core::Error::InvalidKeyCache
                    | peppy_client_core::Error::InvalidProfile
                    | peppy_client_core::Error::StaleKeyEpoch,
                ) => {}
                Err(error) => return Err(core_error(error)),
            }
        }
    }
    let api = Api::new(&credential.origin, &credential.device_token)?;
    // Last server-reported routes, so an offline send can still be checked against them.
    let gateways: Option<Vec<GatewayView>> = fs::read(data_dir.join(GATEWAYS_FILE))
        .ok()
        .filter(|b| b.len() <= 256 * 1024)
        .and_then(|b| serde_json::from_slice(&b).ok())
        .map(sanitize_cached_gateways);
    let revoked_device_ids = load_revoked_devices(&data_dir);
    let gateways = gateways.map(|mut views| {
        views.retain(|view| !revoked_device_ids.contains(&view.id));
        views
    });
    let status = NetStatus {
        gateways_known: gateways.is_some(),
        gateways: gateways.unwrap_or_default(),
        revoked_device_ids,
        ..NetStatus::default()
    };
    Ok(Session {
        distribution: crate::distribution::Distribution::detect(),
        read_authority_gate: Mutex::new(()),
        plugin_fence: Default::default(),
        generation: uuid::Uuid::new_v4().to_string(),
        binding: binding.clone(),
        client,
        api,
        data_dir,
        status: Mutex::new(status),
        gateway_refresh_sequence: std::sync::atomic::AtomicU64::new(0),
        gateway_refresh_state: Mutex::new(crate::sync::GatewayRefreshState::default()),
        progress_mirror: Mutex::new(ProgressMirror::default()),
        apply_batch_lock: tokio::sync::Mutex::new(()),
        live_typing: crate::live_typing::LiveTypingHost::default(),
        previews: Mutex::new(BoundedCache::new(MAX_PREVIEW_CACHE)),
        avatars: Mutex::new(BoundedCache::new(MAX_AVATAR_CACHE)),
        transfer_errors: Mutex::new(HashMap::new()),
        download_retries: Mutex::new(HashMap::new()),
        work_wake: Notify::new(),
        reconnect_wake: Notify::new(),
        live_context_wake: Notify::new(),
        replay_wake: Notify::new(),
        cancel: CancellationToken::new(),
        first_snapshot: tokio::sync::watch::channel(false).0,
        attachment_retention_negotiated: AtomicBool::new(false),
        attachment_retention_supported: AtomicBool::new(false),
        attachment_retention_ready_advertised: AtomicBool::new(false),
        attachment_retention_replay_observed: AtomicBool::new(false),
        attachment_retention_epoch: std::sync::atomic::AtomicU64::new(0),
        attachment_retention_maintenance: tokio::sync::Mutex::new(()),
        draft_push_locks: Mutex::new(HashMap::new()),
        draft_push_evidence: Mutex::new(HashMap::new()),
        draft_review_offset: std::sync::atomic::AtomicUsize::new(0),
        network_drafts: Mutex::new(HashMap::new()),
        network_draft_generation: AtomicU64::new(0),
        #[cfg(test)]
        draft_page_wait: tokio::sync::Notify::new(),
        #[cfg(test)]
        draft_send_wait: None,
        #[cfg(test)]
        draft_discard_wait: tokio::sync::Notify::new(),
        workers: Mutex::new(Vec::new()),
        notifier,
        mismatch: AtomicBool::new(false),
        unlock_observation: Mutex::new(None),
        abandoned_snapshot: Mutex::new(None),
        replay_target_high_water: Mutex::new(None),
        replay_page_in_flight: AtomicBool::new(false),
        repair_wake: Notify::new(),
        repair_attempted: AtomicBool::new(false),
        repair_finished: AtomicBool::new(false),
        snapshot_too_large: Mutex::new(crate::sync::SnapshotTooLargeGate::default()),
        replay_head_asks: Mutex::new(crate::sync::ReplayHeadAsks::default()),
        #[cfg(test)]
        refuse_snapshot_append: Mutex::new(None),
        index_driver_running: AtomicBool::new(false),
        index_driver_ready: AtomicBool::new(false),
        index_driver_saw_indexing: AtomicBool::new(false),
        history_attempts: Mutex::new(HashMap::new()),
        history_interests: Mutex::new(HashMap::new()),
        history_views: Mutex::new(HashMap::new()),
        history_replay_wakes: Mutex::new(HashMap::new()),
        deferred_follow_up: DeferredFollowUp::default(),
        staged_invalidation: AtomicU64::new(0),
        staged_purge: Mutex::new(None),
    })
}

impl Session {
    pub(crate) fn networks_shown(&self) -> bool {
        self.distribution != crate::distribution::Distribution::AppStore
    }

    fn require_networks(&self) -> BridgeResult<()> {
        if !self.networks_shown() {
            return Err(BridgeError::new(
                "unsupported",
                "Connected apps are not available in this build.",
            ));
        }
        Ok(())
    }

    pub(crate) fn check_attachment_distribution(&self, id: AttachmentId) -> BridgeResult<()> {
        if !self.networks_shown()
            && !self
                .client
                .attachment_allowed_without_networks(id)
                .map_err(core_error)?
        {
            self.require_networks()?;
        }
        Ok(())
    }

    pub(crate) fn check_draft_media_distribution(
        &self,
        input: &DraftInput,
        include_stored: bool,
    ) -> BridgeResult<()> {
        if self.networks_shown() {
            return Ok(());
        }
        for id in &input.attachment_ids {
            let id = AttachmentId::from_str(id).map_err(|_| {
                BridgeError::new("invalid-attachment", "The attachment ID is invalid.")
            })?;
            self.check_attachment_distribution(id)?;
        }
        if include_stored {
            if let Ok(id) = DraftId::from_str(&input.id) {
                if let Some(draft) = self.client.compose_draft(id).map_err(core_error)? {
                    for id in draft.attachment_ids {
                        self.check_attachment_distribution(id)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn check_message_distribution(&self, id: &str) -> BridgeResult<()> {
        if !self.networks_shown() {
            if let Ok(id) = MessageId::from_str(id) {
                if self
                    .client
                    .network_message_conversation(id)
                    .map_err(core_error)?
                    .is_some()
                {
                    self.require_networks()?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn draft_push_lock(&self, draft_id: DraftId) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .draft_push_locks
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(&draft_id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(draft_id, Arc::downgrade(&lock));
        lock
    }
    pub(crate) fn mark_first_snapshot_served(&self) {
        self.first_snapshot.send_replace(true);
    }

    pub(crate) async fn first_snapshot_or_timeout(&self) {
        let mut snapshot = self.first_snapshot.subscribe();
        tokio::select! {
            _ = self.cancel.cancelled() => {},
            _ = tokio::time::sleep(std::time::Duration::from_secs(10)) => {},
            _ = snapshot.wait_for(|served| *served) => {},
        }
    }
    pub fn is_revoked(&self) -> bool {
        self.status
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .revoked
    }

    /// Opaque snapshot invalidation hint; this is not an acknowledgement authority or credential.
    pub(crate) fn attachment_retention_session_scope_id(&self) -> String {
        format!(
            "{}:{}",
            self.generation,
            self.attachment_retention_epoch.load(Ordering::Acquire)
        )
    }

    /// Must run before a snapshot promotion can replace core retention state.
    pub(crate) fn begin_attachment_retention_restore(&self) {
        self.attachment_retention_epoch
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.attachment_retention_replay_observed
            .store(false, std::sync::atomic::Ordering::Release);
        self.attachment_retention_ready_advertised
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

fn sanitize_cached_gateways(mut gateways: Vec<GatewayView>) -> Vec<GatewayView> {
    for gateway in &mut gateways {
        gateway.supports_mms &= gateway.mms_content_version.unwrap_or(0) >= 2;
        gateway.availability = peppy_desktop_api::GatewayAvailability::Unknown;
        gateway.last_seen_age_seconds = None;
        gateway.presence = None;
        gateway.wake_route = false;
        gateway.online = false;
    }
    gateways
}

fn load_revoked_devices(data_dir: &Path) -> HashSet<String> {
    use std::io::Read;
    let Some(ids) = fs::File::open(data_dir.join(REVOKED_DEVICES_FILE))
        .ok()
        .and_then(|file| {
            let mut bytes = Vec::new();
            file.take(64 * 1024 + 1).read_to_end(&mut bytes).ok()?;
            (bytes.len() <= 64 * 1024).then_some(bytes)
        })
        .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
        .filter(|ids| {
            ids.len() <= MAX_REVOKED_DEVICES
                && ids.iter().all(|id| uuid::Uuid::parse_str(id).is_ok())
        })
    else {
        return HashSet::new();
    };
    ids.into_iter().collect()
}

pub use peppy_desktop_api::compose::DraftInput;

pub(crate) fn compose_error(error: ComposeError) -> BridgeError {
    match error {
        ComposeError::Ui { code, message } => BridgeError::new(code, message),
        ComposeError::Core(error) => core_error(error),
        ComposeError::AfterRoute {
            source,
            current_revision,
        } => match source {
            peppy_client_core::Error::DraftMoved { .. }
            | peppy_client_core::Error::DraftClearedBySend { .. } => core_error(source),
            source => core_error(source).with_revision(current_revision),
        },
    }
}

impl Session {
    /// Reads the core-owned vault policy and wakes outbound sync after a legacy adoption.
    pub fn notification_preferences(
        &self,
        settings: &NotificationSettings,
    ) -> BridgeResult<NotificationPreferences> {
        self.read_notification_preferences(settings, PreferenceRead::Snapshot)
    }

    /// Reads the core-owned policy for native delivery, refusing unresolved legacy migration.
    pub fn delivery_notification_preferences(
        &self,
        settings: &NotificationSettings,
    ) -> BridgeResult<NotificationPreferences> {
        self.read_notification_preferences(settings, PreferenceRead::Delivery)
    }

    fn read_notification_preferences(
        &self,
        settings: &NotificationSettings,
        read: PreferenceRead,
    ) -> BridgeResult<NotificationPreferences> {
        let (preferences, adopted) =
            settings.notification_preferences(&self.client, &self.binding, read)?;
        if adopted {
            self.notify();
        }
        Ok(preferences)
    }

    pub(crate) fn register_started(session: &Arc<Self>) {
        let mut sessions = started_sessions()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        sessions.retain(|session| session.strong_count() != 0);
        sessions.push(Arc::downgrade(session));
    }

    pub(crate) fn active_and_retired() -> Vec<Arc<Self>> {
        let mut sessions = started_sessions()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let active = sessions.iter().filter_map(Weak::upgrade).collect();
        sessions.retain(|session| session.strong_count() != 0);
        active
    }
    pub(crate) fn track_worker(&self, worker: tokio::task::JoinHandle<()>) {
        self.workers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(worker);
    }

    pub(crate) fn take_workers(&self) -> Vec<tokio::task::JoinHandle<()>> {
        std::mem::take(
            &mut *self
                .workers
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()),
        )
    }

    pub(crate) fn retain_workers(&self, workers: Vec<tokio::task::JoinHandle<()>>) {
        self.workers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .extend(workers);
    }

    pub fn request_work(&self) {
        self.work_wake.notify_one();
    }

    pub fn request_replay(&self) {
        self.replay_wake.notify_one();
    }

    pub fn attach_history_interest(
        &self,
        attempt: uuid::Uuid,
        window: &str,
    ) -> (CancellationToken, bool) {
        self.history_views
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(window.to_owned(), attempt);
        self.history_interests
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entry(attempt)
            .or_default()
            .insert(window.to_owned());
        let mut attempts = self
            .history_attempts
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match attempts.entry(attempt) {
            std::collections::hash_map::Entry::Occupied(entry) => (entry.get().clone(), false),
            std::collections::hash_map::Entry::Vacant(entry) => {
                (entry.insert(CancellationToken::new()).clone(), true)
            }
        }
    }

    pub fn detach_history_interest(&self, attempt: uuid::Uuid, window: &str) -> bool {
        let removed_view = {
            let mut views = self
                .history_views
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if views.get(window) == Some(&attempt) {
                views.remove(window);
                true
            } else {
                false
            }
        };
        let mut interests = self
            .history_interests
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let Some(windows) = interests.get_mut(&attempt) else {
            return removed_view;
        };
        let removed_interest = windows.remove(window);
        if windows.is_empty() {
            interests.remove(&attempt);
        }
        removed_view || removed_interest
    }

    pub fn history_view(&self, window: &str) -> Option<uuid::Uuid> {
        self.history_views
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(window)
            .copied()
    }

    pub fn claim_history_replay_wake(&self, attempt: uuid::Uuid, generation: i64) -> bool {
        let mut wakes = self
            .history_replay_wakes
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if wakes.get(&attempt) == Some(&generation) {
            return false;
        }
        wakes.insert(attempt, generation);
        true
    }

    pub fn active_history_attempts(&self) -> Vec<uuid::Uuid> {
        self.history_attempts
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .keys()
            .copied()
            .collect()
    }

    pub fn history_attempt_token(&self, attempt: uuid::Uuid) -> Option<CancellationToken> {
        self.history_attempts
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(&attempt)
            .cloned()
    }

    pub fn finish_history_attempt(&self, attempt: uuid::Uuid) {
        if let Some(token) = self
            .history_attempts
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&attempt)
        {
            token.cancel();
        }
        self.history_interests
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&attempt);
        self.history_replay_wakes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&attempt);
    }

    pub(crate) fn bind_staged_purge(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self
            .staged_purge
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(hook);
    }

    pub(crate) fn staged_invalidation_generation(&self) -> u64 {
        self.staged_invalidation.load(Ordering::Acquire)
    }

    pub(crate) fn invalidate_staged_snapshots(&self) {
        self.staged_invalidation.fetch_add(1, Ordering::AcqRel);
        let purge = self
            .staged_purge
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        if let Some(purge) = purge {
            purge();
        }
    }

    pub fn notify(&self) {
        self.invalidate_staged_snapshots();
        self.deferred_follow_up.reset();
        self.live_context_wake.notify_one();
        (self.notifier)();
    }

    pub(crate) fn repair_exhausted(&self) -> bool {
        self.repair_attempted.load(Ordering::SeqCst) && self.repair_finished.load(Ordering::SeqCst)
    }

    pub(crate) fn set_staging_progress(&self, staging: Option<(u64, u64)>, force: bool) {
        self.progress_mirror
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .set_staging(staging);
        self.notify_progress(force);
    }

    pub(crate) fn set_apply_remaining(&self, remaining: u64) {
        self.progress_mirror
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .set_apply_remaining(remaining);
    }

    pub(crate) fn set_bootstrap(&self, bootstrap: bool, force: bool) {
        self.progress_mirror
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .bootstrap = bootstrap;
        self.notify_progress(force);
    }

    pub(crate) fn notify_progress(&self, force: bool) {
        let should_notify = {
            let mut mirror = self
                .progress_mirror
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let phase = mirror.phase();
            let now = std::time::Instant::now();
            let notify = force
                || phase != mirror.last_phase
                || mirror.last_notify.is_none_or(|last| {
                    now.duration_since(last) >= std::time::Duration::from_secs(1)
                });
            if notify {
                mirror.last_phase = phase;
                mirror.last_notify = Some(now);
            }
            notify
        };
        if should_notify {
            self.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn snapshot_applying(&self) -> bool {
        self.progress_mirror
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .phase()
            == MirrorPhase::Applying
    }

    /// Whether the unlocked profile no longer matches the vault. Plugins never run for such a session.
    pub(crate) fn profile_mismatched(&self) -> bool {
        self.mismatch.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn set_mismatch(&self, mismatch: bool) {
        let changed = {
            let _gate = self
                .read_authority_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            self.mismatch.swap(mismatch, Ordering::AcqRel) != mismatch
        };
        self.invalidate_staged_snapshots();
        if mismatch {
            self.plugin_fence.trip();
        }
        if changed {
            self.live_context_wake.notify_one();
        }
    }

    pub(crate) fn set_mismatch_for_vault(&self, observed: &VaultSummary) {
        let (accepted, changed) = {
            let _gate = self
                .read_authority_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let status = self.status.lock().unwrap_or_else(|p| p.into_inner());
            let mut prior = self
                .unlock_observation
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if status
                .vault
                .as_ref()
                .is_some_and(|vault| vault.epoch > observed.epoch)
                || prior
                    .as_ref()
                    .is_some_and(|previous| previous.epoch > observed.epoch)
            {
                (false, false)
            } else {
                *prior = Some(observed.clone());
                (true, !self.mismatch.swap(true, Ordering::AcqRel))
            }
        };
        if accepted {
            self.invalidate_staged_snapshots();
            self.plugin_fence.trip();
        }
        if changed {
            self.live_context_wake.notify_one();
        }
    }

    /// Reads the committed replay frontiers for the next sanitized snapshot.
    pub fn replay_progress(&self) -> BridgeResult<ReplayProgress> {
        self.client.replay_progress().map_err(core_error)
    }

    /// Records the authenticated replay cut only after its page has committed locally.
    pub fn set_replay_target_high_water(&self, target: Option<Cursor>) {
        *self
            .replay_target_high_water
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = target;
    }

    /// Returns the transient authenticated replay cut for sanitized snapshot construction.
    pub fn replay_target_high_water(&self) -> Option<Cursor> {
        *self
            .replay_target_high_water
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    pub(crate) fn replay_page_in_flight(&self) -> ReplayPageInFlight<'_> {
        self.replay_page_in_flight.store(true, Ordering::Release);
        ReplayPageInFlight(self)
    }

    /// Whether a known replay cut remains ahead of the locally received frontier.
    pub fn catching_up(&self) -> BridgeResult<bool> {
        let progress = self.replay_progress()?;
        Ok(self.replay_page_in_flight.load(Ordering::Acquire)
            || replay_is_behind(&progress, self.replay_target_high_water()))
    }

    /// Whether the live WebSocket is negotiated. Trusted host state, never renderer input.
    pub fn connected(&self) -> bool {
        self.status
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .live
    }

    /// Whether every row through the newest committed server head is applied. Uses the replay
    /// cut recorded after a non-empty page commits, the receive frontier, and the sync phase
    /// (snapshot staging, key waits, apply backlog). Not current before the first non-empty page
    /// of this session, and not while a page is in flight.
    pub fn sync_current(&self) -> BridgeResult<bool> {
        if !self.connected() || self.replay_target_high_water().is_none() || self.catching_up()? {
            return Ok(false);
        }
        Ok(matches!(
            self.sync_progress()?.phase,
            dto::SyncProgressPhase::Current
        ))
    }

    fn sync_progress(&self) -> BridgeResult<dto::SyncProgress> {
        let progress = self.replay_progress()?;
        let target_high_water = self.replay_target_high_water();
        let (staging, apply_remaining, apply_total, bootstrap) = {
            let mirror = self
                .progress_mirror
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            (
                mirror.staging,
                mirror.apply_remaining,
                mirror.apply_total,
                mirror.bootstrap,
            )
        };
        let history_block = if history_block_fallback(
            &progress,
            target_high_water,
            staging,
            apply_remaining,
            bootstrap,
        ) {
            self.client.history_block().ok().flatten()
        } else {
            None
        };
        let mut view = Self::sync_progress_view(
            progress,
            target_high_water,
            staging,
            apply_remaining,
            apply_total,
            bootstrap,
            (history_block, self.repair_exhausted()),
        );
        if let Some(recovery) = self.client.decoder_recovery_pending().map_err(core_error)? {
            apply_decoder_progress(&mut view, recovery);
        }
        Ok(view)
    }

    fn sync_progress_view(
        progress: ReplayProgress,
        target_high_water: Option<Cursor>,
        staging: Option<(u64, u64)>,
        apply_remaining: u64,
        apply_total: Option<u64>,
        bootstrap: bool,
        (history_block, repair_exhausted): (Option<HistoryBlock>, bool),
    ) -> dto::SyncProgress {
        let phase = if staging.is_some() {
            dto::SyncProgressPhase::Receiving
        } else if progress.waiting_for_keys > 0 {
            dto::SyncProgressPhase::WaitingForKeys
        } else if apply_remaining > 0 {
            dto::SyncProgressPhase::Applying
        } else if bootstrap || replay_is_behind(&progress, target_high_water) {
            dto::SyncProgressPhase::Receiving
        } else if history_block_fallback(
            &progress,
            target_high_water,
            staging,
            apply_remaining,
            bootstrap,
        ) {
            match history_block {
                Some(HistoryBlock::Repairing) if repair_exhausted => {
                    dto::SyncProgressPhase::Blocked
                }
                Some(HistoryBlock::Repairing) => dto::SyncProgressPhase::Repairing,
                Some(HistoryBlock::Failed) => dto::SyncProgressPhase::Blocked,
                Some(HistoryBlock::Withheld) => dto::SyncProgressPhase::Current,
                None => dto::SyncProgressPhase::Applying,
            }
        } else {
            dto::SyncProgressPhase::Current
        };
        dto::SyncProgress {
            phase,
            update_completed: None,
            update_total: None,
            received_through: progress.received_through.0.to_string(),
            processed_through: progress.processed_through.0.to_string(),
            target_high_water: target_high_water.map(|target| target.0.to_string()),
            snapshot_received: staging.map(|(received, _)| received.to_string()),
            snapshot_expected: staging.map(|(_, expected)| expected.to_string()),
            snapshot_remaining: staging
                .map(|(received, expected)| expected.saturating_sub(received).to_string())
                .or_else(|| {
                    (progress.waiting_for_keys == 0 && apply_remaining > 0)
                        .then(|| apply_remaining.to_string())
                }),
            snapshot_total: (staging.is_none()
                && progress.waiting_for_keys == 0
                && apply_remaining > 0)
                .then_some(apply_total)
                .flatten()
                .map(|total| total.max(apply_remaining).to_string()),
        }
    }

    pub fn notify_deferred_follow_up(&self) {
        (self.notifier)();
    }

    pub fn consume_deferred_follow_up(&self) {
        self.deferred_follow_up.consume();
    }

    pub fn schedule_deferred_follow_up(&self, hydration: DeferredHydration) -> bool {
        self.deferred_follow_up.schedule(hydration)
    }

    pub fn gateways(&self) -> (Vec<GatewayView>, bool) {
        let status = self
            .status
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        (status.gateways.clone(), status.gateways_known)
    }

    pub fn revoked_devices(&self) -> HashSet<String> {
        self.status
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .revoked_device_ids
            .clone()
    }

    /// CAS draft save. Text, recipients, attachments and route are persisted together.
    pub fn save_draft(&self, input: &DraftInput) -> BridgeResult<DraftView> {
        self.save_draft_as_of(input, self.network_draft_generation())
    }

    /// `save_draft` for a save admitted at `admitted` (see `network_draft_generation`). A network
    /// save admitted before a lock or retire is refused instead of repopulating the drafts.
    pub fn save_draft_as_of(&self, input: &DraftInput, admitted: u64) -> BridgeResult<DraftView> {
        self.check_draft_media_distribution(input, false)?;
        if let Some(conversation) = self.network_draft_target(&input.conversation_id)? {
            return self.save_network_draft(conversation, input, admitted);
        }
        let previous = DraftId::from_str(&input.id)
            .ok()
            .and_then(|id| self.client.compose_draft(id).ok().flatten());
        let saved = compose::save_draft(&self.client, input).map_err(compose_error)?;
        if previous.as_ref().is_none_or(|old| {
            old.draft_id.to_string() != saved.id
                || old.conversation_id.to_string() != saved.conversation_id
        }) {
            self.notify();
        }
        let draft_id = DraftId::from_str(&saved.id).map_err(|_| BridgeError::host_state())?;
        let draft = self
            .client
            .compose_draft(draft_id)
            .map_err(core_error)?
            .ok_or_else(BridgeError::host_state)?;
        self.draft_view(&draft)
    }

    pub(crate) fn draft_view(
        &self,
        draft: &peppy_client_core::ComposeDraft,
    ) -> BridgeResult<DraftView> {
        self.draft_view_if_present(draft)?
            .ok_or_else(|| core_error(peppy_client_core::Error::NotFound))
    }

    /// The snapshot reads the draft list and view under separate store locks, so the sync worker
    /// can delete a draft between those reads.
    pub(crate) fn draft_view_if_present(
        &self,
        draft: &peppy_client_core::ComposeDraft,
    ) -> BridgeResult<Option<DraftView>> {
        let states = match self.client.draft_attachment_states(draft.draft_id) {
            Ok(states) => states,
            Err(peppy_client_core::Error::NotFound) => return Ok(None),
            Err(error) => return Err(core_error(error)),
        };
        let states: HashMap<_, _> = states.into_iter().collect();
        let errors = self
            .transfer_errors
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let attachments = draft
            .attachment_ids
            .iter()
            .map(|id| {
                let Ok(info) = self.client.attachment_info(*id) else {
                    return missing_draft_attachment_view(*id, states.get(id).copied());
                };
                let preview = self.check_attachment_distribution(*id).ok().and_then(|()| {
                    self.previews
                        .lock()
                        .ok()
                        .and_then(|cache| cache.get(id))
                        .flatten()
                });
                let mut view = dto::attachment_view(&info, errors.get(id).cloned(), preview);
                view.draft_state = states.get(id).copied().map(draft_attachment_state_label);
                view
            })
            .collect();
        let mut view =
            peppy_desktop_api::draft_view_with_sync(&self.client, draft).map_err(core_error)?;
        view.attachments = Some(attachments);
        Ok(Some(view))
    }

    pub fn discard_draft(
        &self,
        input: &peppy_desktop_api::compose::DiscardDraftInput,
    ) -> BridgeResult<()> {
        compose::discard_draft(&self.client, input).map_err(compose_error)?;
        self.notify();
        Ok(())
    }

    pub fn begin_compose_intent(
        &self,
        input: &compose::BeginComposeIntentInput,
    ) -> BridgeResult<DraftView> {
        let draft = compose::begin_compose_intent(&self.client, input).map_err(compose_error)?;
        self.notify();
        Ok(draft)
    }

    pub fn end_compose_intent(
        &self,
        input: &compose::EndComposeIntentInput,
    ) -> BridgeResult<DraftView> {
        let draft = compose::end_compose_intent(&self.client, input).map_err(compose_error)?;
        self.notify();
        Ok(draft)
    }

    fn group_member_owner_available(
        &self,
        conversation: ConversationId,
        gateways: &[GatewayView],
    ) -> BridgeResult<bool> {
        let owner = self
            .client
            .group_member_change_owner(conversation)
            .map_err(core_error)?;
        Ok(owner.is_some_and(|id| {
            let owner = id.to_string();
            gateways.iter().any(|gateway| gateway.id == owner)
        }))
    }

    pub fn request_group_member_change(
        &self,
        input: &peppy_desktop_api::group_member_change::GroupMemberChangeInput,
    ) -> BridgeResult<peppy_desktop_api::group_member_change::GroupMemberChangeResultView> {
        let conversation = ConversationId::from_str(&input.conversation_id).map_err(|_| {
            BridgeError::new(
                "invalid-request",
                "The group member change request is invalid.",
            )
        })?;
        let (gateways, _) = self.gateways();
        if !self.group_member_owner_available(conversation, &gateways)? {
            return Ok(
                peppy_desktop_api::group_member_change::GroupMemberChangeResultView {
                    accepted: false,
                    request_id: None,
                    reason: Some("group_unavailable".into()),
                },
            );
        }
        let result = peppy_desktop_api::group_member_change::request_group_member_change(
            &self.client,
            input,
        )
        .map_err(compose_error)?;
        if result.accepted {
            self.request_work();
        }
        self.notify();
        Ok(result)
    }

    pub fn dismiss_group_member_change(&self, request_id: &str) -> BridgeResult<()> {
        peppy_desktop_api::group_member_change::dismiss_group_member_change(
            &self.client,
            request_id,
        )
        .map_err(compose_error)?;
        self.notify();
        Ok(())
    }

    /// Admits a network conversation; returns false for the carrier branch.
    fn admit_network_conversation(&self, conversation: ConversationId) -> BridgeResult<bool> {
        let is_network = self
            .client
            .network_conversation_exists(conversation)
            .map_err(core_error)?;
        if is_network {
            self.require_networks()?;
        }
        Ok(is_network)
    }

    pub(crate) fn set_visible_conversation_pinned(
        &self,
        id: ConversationId,
        pinned: bool,
    ) -> BridgeResult<()> {
        self.admit_network_conversation(id)?;
        self.client
            .set_conversation_pinned(id, pinned)
            .map_err(core_error)
    }

    pub(crate) fn set_visible_conversation_folder(
        &self,
        id: ConversationId,
        folder: ConversationFolder,
    ) -> BridgeResult<()> {
        self.admit_network_conversation(id)?;
        if self.networks_shown() {
            self.client.set_conversation_folder(id, folder)
        } else {
            self.client.set_carrier_conversation_folder(id, folder)
        }
        .map_err(core_error)
    }

    /// The network conversation named by `conversation_id`, when it is one.
    pub(crate) fn network_draft_target(
        &self,
        conversation_id: &str,
    ) -> BridgeResult<Option<ConversationId>> {
        let Ok(conversation) = ConversationId::from_str(conversation_id) else {
            return Ok(None);
        };
        Ok(self
            .admit_network_conversation(conversation)?
            .then_some(conversation))
    }

    /// The generation of the in-memory network drafts. Capture it when a save or send is admitted.
    pub fn network_draft_generation(&self) -> u64 {
        self.network_draft_generation.load(Ordering::Acquire)
    }

    fn save_network_draft(
        &self,
        conversation: ConversationId,
        input: &DraftInput,
        admitted: u64,
    ) -> BridgeResult<DraftView> {
        if !input.attachment_ids.is_empty() {
            return Err(network_attachment_refused());
        }
        // The reply target is the composer's send request (`replyTo`), not part of the saved draft.
        compose::draft_reply_target(input).map_err(compose_error)?;
        let saved = {
            let mut drafts = self
                .network_drafts
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if self.network_draft_generation() != admitted {
                return Err(session_changed());
            }
            let current = drafts.get(&conversation).map_or(0, |draft| draft.revision);
            if input.expected_revision != current.to_string() {
                return Err(
                    BridgeError::new("stale-draft", "The draft changed elsewhere.")
                        .with_revision(current),
                );
            }
            let id = if input.id.is_empty() {
                conversation.to_string()
            } else {
                input.id.clone()
            };
            let draft = NetworkDraft {
                id,
                text: input.text.clone(),
                revision: current + 1,
            };
            drafts.insert(conversation, draft.clone());
            draft
        };
        self.notify();
        Ok(network_draft_view(conversation, &saved))
    }

    /// The in-memory draft of a network conversation, with its revision. After a send the text is
    /// empty but the revision stays, so a reload hands the composer the revision for its next save.
    fn network_draft_snapshot(&self, conversation: ConversationId) -> Option<DraftView> {
        self.network_drafts
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(&conversation)
            .map(|draft| network_draft_view(conversation, draft))
    }

    /// Queues the send. The text is the stored draft; the reply target is the send request's own
    /// `replyTo`, as the composer sent it. The drafts lock is held across the queue, so a lock or
    /// retire cannot interleave with a send admitted before it.
    fn send_network_draft(
        &self,
        conversation: ConversationId,
        input: &DraftInput,
        admitted: u64,
    ) -> BridgeResult<peppy_desktop_api::SendResultView> {
        if !input.attachment_ids.is_empty() {
            return Err(network_attachment_refused());
        }
        let reply = compose::draft_reply_target(input).map_err(compose_error)?;
        let mut drafts = self
            .network_drafts
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if self.network_draft_generation() != admitted {
            return Err(session_changed());
        }
        let stored = drafts.get(&conversation).cloned().unwrap_or_default();
        if input.expected_revision != stored.revision.to_string() {
            return Err(
                BridgeError::new("stale-draft", "The draft changed elsewhere.")
                    .with_revision(stored.revision),
            );
        }
        peppy_desktop_api::networks::queue_network_send(
            &self.client,
            &conversation.to_string(),
            &stored.text,
            reply.map(|id| id.to_string()).as_deref(),
        )
        .map_err(core_error)?;
        // The sent text leaves memory; the revision stays so the next save is a valid CAS.
        drafts.insert(
            conversation,
            NetworkDraft {
                id: stored.id,
                text: String::new(),
                revision: stored.revision + 1,
            },
        );
        drop(drafts);
        self.notify();
        self.request_work();
        Ok(peppy_desktop_api::SendResultView {
            accepted: true,
            status: "queued-local",
            reason: None,
            revision: Some((stored.revision + 1).to_string()),
            parts: None,
            group: None,
            refused_attachment_ids: None,
        })
    }

    /// Drops every in-memory network draft and fences saves and sends admitted before now. Called
    /// on app lock, sign-out and binding change.
    pub(crate) fn clear_network_drafts(&self) {
        self.invalidate_staged_snapshots();
        let mut drafts = self
            .network_drafts
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        self.network_draft_generation.fetch_add(1, Ordering::AcqRel);
        drafts.clear();
    }

    /// Queues locally only after shared composition policy accepts the stored draft.
    pub fn send_draft(
        &self,
        input: &DraftInput,
    ) -> BridgeResult<peppy_desktop_api::SendResultView> {
        self.send_draft_as_of(input, self.network_draft_generation())
    }

    /// `send_draft` for a send admitted at `admitted`; a network send admitted before a lock or
    /// retire is refused.
    pub fn send_draft_as_of(
        &self,
        input: &DraftInput,
        admitted: u64,
    ) -> BridgeResult<peppy_desktop_api::SendResultView> {
        self.check_draft_media_distribution(input, true)?;
        if let Some(conversation) = self.network_draft_target(&input.conversation_id)? {
            return self.send_network_draft(conversation, input, admitted);
        }
        let (gateways, known) = self.gateways();
        let result = compose::send_draft(&self.client, input, known.then_some(gateways.as_slice()))
            .map_err(compose_error)?;
        self.request_work();
        Ok(result)
    }

    /// Explicit copy of a stranded send, routed like a draft send; the roster's revoked devices
    /// decide whether the original may be copied.
    pub fn send_again(
        &self,
        input: &peppy_desktop_api::compose::SendAgainInput,
    ) -> BridgeResult<peppy_desktop_api::compose::SendAgainResultView> {
        let (gateways, known) = self.gateways();
        let revoked = self.revoked_devices();
        let result = compose::send_again(
            &self.client,
            input,
            known.then_some(gateways.as_slice()),
            &revoked,
        )
        .map_err(compose_error)?;
        self.request_work();
        Ok(result)
    }

    pub fn mark_seen(&self, ids: &[String]) -> BridgeResult<()> {
        self.mark_seen_scoped(ids, None)
    }

    /// Marks `message_id` and every earlier unread message in its conversation read.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    pub fn mark_read_through(&self, message_id: MessageId) -> BridgeResult<u64> {
        let batches = self
            .client
            .unread_message_batches_through(message_id)
            .map_err(core_error)?;
        self.apply_read_batches(batches, |batch| self.client.mark_read_batch(batch))
            .map_err(core_error)
    }

    /// Moves this device's read watermark of a network conversation to `message_id`. Returns
    /// whether it advanced; a watermark never moves backwards.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    pub fn mark_network_read_through(
        &self,
        conversation_id: ConversationId,
        message_id: MessageId,
    ) -> BridgeResult<bool> {
        self.require_networks()?;
        let advanced = self
            .client
            .set_network_read_watermark(conversation_id, message_id)
            .map_err(core_error)?;
        if advanced {
            self.notify();
        }
        Ok(advanced)
    }

    pub fn mark_all_read(&self) -> BridgeResult<String> {
        let batches = self.client.unread_message_batches().map_err(core_error)?;
        let carrier = self
            .apply_read_batches(batches, |batch| self.client.mark_read_batch(batch))
            .map_err(core_error)?;
        let network = self.mark_network_conversations_read()?;
        Ok((carrier + network).to_string())
    }

    /// Moves each unread network conversation's watermark to its newest message. Returns how many
    /// watermarks advanced.
    fn mark_network_conversations_read(&self) -> BridgeResult<u64> {
        let mut moved = 0;
        for (conversation, message) in self.network_read_targets()? {
            if self.mark_network_read_through(conversation, message)? {
                moved += 1;
            }
        }
        Ok(moved)
    }

    /// Each unread network conversation in the inbox, with its newest message: the watermarks that
    /// mark-all moves. Spam and archived conversations stay unread, as carrier mark-all does.
    fn network_read_targets(&self) -> BridgeResult<Vec<(ConversationId, MessageId)>> {
        if !self.networks_shown() {
            return Ok(Vec::new());
        }
        let unread: Vec<ConversationId> = self
            .client
            .network_conversations()
            .map_err(core_error)?
            .iter()
            .filter(|view| view.unread_count > 0)
            .map(|view| view.conversation_id)
            .collect();
        let folders = self.pin_states(&unread)?;
        let inbox: Vec<ConversationId> = unread
            .into_iter()
            .filter(|id| {
                folders
                    .get(id)
                    .is_some_and(|(_, folder)| *folder == ConversationFolder::Inbox)
            })
            .collect();
        // The newest (sent, id) of each thread, read in batches. The store's key is the greatest
        // pair, so ties at the newest time resolve by message id, not by insertion order.
        let mut targets = Vec::new();
        for chunk in inbox.chunks(CLIENT_BATCH) {
            let newest = self
                .client
                .network_latest_message_keys(chunk)
                .map_err(core_error)?;
            targets.extend(
                chunk
                    .iter()
                    .filter_map(|id| newest.get(id).map(|(_, message)| (*id, *message))),
            );
        }
        Ok(targets)
    }

    pub(crate) fn cancel_session(&self) {
        {
            let _gate = self
                .read_authority_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            self.cancel.cancel();
        }
        self.clear_network_drafts();
        self.plugin_fence.trip();
    }

    pub(crate) fn mark_revoked(&self) {
        {
            let _gate = self
                .read_authority_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            self.set_status(|status| {
                status.revoked = true;
                status.live = false;
                status.error_code = Some("revoked");
            });
            self.cancel.cancel();
        }
        self.clear_network_drafts();
        self.plugin_fence.trip();
    }

    pub(crate) fn try_lock_read_authority(&self) -> Result<std::sync::MutexGuard<'_, ()>, ()> {
        self.read_authority_gate.try_lock().map_err(|_| ())
    }

    pub(crate) fn activate_epoch_if_newer(&self, epoch: u32) -> BridgeResult<()> {
        let activated = {
            let _gate = self
                .read_authority_gate
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if self
                .client
                .key_status()
                .map_err(core_error)?
                .active_epoch
                .is_some_and(|active| active < epoch)
            {
                self.client.activate_epoch(epoch).map_err(core_error)?;
                true
            } else {
                false
            }
        };
        if activated {
            self.invalidate_staged_snapshots();
        }
        Ok(())
    }

    pub(crate) fn mark_all_read_authorized<P>(
        &self,
        still_authorized: impl FnMut(&peppy_client_core::KeyStatus) -> BridgeResult<bool>,
        on_authorized: impl FnOnce() -> P,
    ) -> Result<u64, AuthorizedBatchError> {
        self.mark_all_read_authorized_with(
            still_authorized,
            on_authorized,
            || {},
            |_| {},
            #[cfg(test)]
            |_| {},
        )
    }

    pub(crate) fn mark_all_read_authorized_with<P>(
        &self,
        mut still_authorized: impl FnMut(&peppy_client_core::KeyStatus) -> BridgeResult<bool>,
        on_authorized: impl FnOnce() -> P,
        mut after_initial_key_status: impl FnMut(),
        mut before_batch_gate: impl FnMut(usize),
        #[cfg(test)] mut after_batch_authorized: impl FnMut(usize),
    ) -> Result<u64, AuthorizedBatchError> {
        let keys = self
            .client
            .key_status()
            .map_err(|e| AuthorizedBatchError::Core(core_error(e)))?;
        after_initial_key_status();
        {
            let _gate = self
                .read_authority_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if !still_authorized(&keys).map_err(AuthorizedBatchError::Core)? {
                return Err(AuthorizedBatchError::Unauthorized);
            }
        }
        let batches = self
            .client
            .unread_message_batches()
            .map_err(|e| AuthorizedBatchError::Core(core_error(e)))?;
        let network = self
            .network_read_targets()
            .map_err(AuthorizedBatchError::Core)?;
        if batches.is_empty() && network.is_empty() {
            let keys = self
                .client
                .key_status()
                .map_err(|e| AuthorizedBatchError::Core(core_error(e)))?;
            let _gate = self
                .read_authority_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            return if still_authorized(&keys).map_err(AuthorizedBatchError::Core)? {
                Ok(0)
            } else {
                Err(AuthorizedBatchError::Unauthorized)
            };
        }
        let _progress = {
            let keys = self
                .client
                .key_status()
                .map_err(|e| AuthorizedBatchError::Core(core_error(e)))?;
            {
                let _gate = self
                    .read_authority_gate
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if !still_authorized(&keys).map_err(AuthorizedBatchError::Core)? {
                    return Err(AuthorizedBatchError::Unauthorized);
                }
            }
            on_authorized()
        };
        let mut batch_index = 0;
        let carrier = self.apply_read_batches(batches, |batch| {
            let keys = self
                .client
                .key_status()
                .map_err(|e| AuthorizedBatchError::Core(core_error(e)))?;
            before_batch_gate(batch_index);
            batch_index += 1;
            let _gate = self
                .read_authority_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if !still_authorized(&keys).map_err(AuthorizedBatchError::Core)? {
                return Err(AuthorizedBatchError::Unauthorized);
            }
            #[cfg(test)]
            after_batch_authorized(batch_index - 1);
            self.client
                .mark_read_batch(batch)
                .map_err(|e| AuthorizedBatchError::Core(core_error(e)))
        })?;
        let moved = self.mark_network_targets_authorized(network, &mut still_authorized)?;
        Ok(carrier + moved)
    }

    /// Moves network watermarks one at a time, each under the authority gate after a fresh
    /// authorization check. Returns how many advanced.
    fn mark_network_targets_authorized(
        &self,
        targets: Vec<(ConversationId, MessageId)>,
        still_authorized: &mut impl FnMut(&peppy_client_core::KeyStatus) -> BridgeResult<bool>,
    ) -> Result<u64, AuthorizedBatchError> {
        let mut moved = 0;
        for (conversation, message) in targets {
            let keys = self
                .client
                .key_status()
                .map_err(|e| AuthorizedBatchError::Core(core_error(e)))?;
            let advanced = {
                let _gate = self
                    .read_authority_gate
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if !still_authorized(&keys).map_err(AuthorizedBatchError::Core)? {
                    return Err(AuthorizedBatchError::Unauthorized);
                }
                self.client
                    .set_network_read_watermark(conversation, message)
                    .map_err(|e| AuthorizedBatchError::Core(core_error(e)))?
            };
            if advanced {
                moved += 1;
                self.notify();
            }
        }
        Ok(moved)
    }

    fn apply_read_batches<E>(
        &self,
        batches: Vec<Vec<MessageId>>,
        mut apply: impl FnMut(&[MessageId]) -> Result<u64, E>,
    ) -> Result<u64, E> {
        let batch_count = batches.len();
        let mut changed_total = 0;
        for (index, batch) in batches.into_iter().enumerate() {
            match apply(&batch) {
                Ok(changed) => changed_total += changed,
                Err(error) => {
                    if changed_total > 0 {
                        self.notify();
                        self.request_work();
                    }
                    return Err(error);
                }
            }
            if index + 1 < batch_count {
                std::thread::yield_now();
            }
        }
        if changed_total > 0 {
            self.notify();
            self.request_work();
        }
        Ok(changed_total)
    }

    pub fn redirected_conversation(
        &self,
        source: ConversationId,
    ) -> BridgeResult<Option<ConversationId>> {
        self.client
            .conversation_redirect(source)
            .map_err(core_error)
    }

    /// Validates a complete batch before applying any read marks. Composer
    /// ownership loads its transcript exactly once, so mixed-conversation IDs
    /// cannot partially acknowledge messages before the scope error is found.
    /// The one network thread a batch of message ids belongs to, with the batch's newest message in
    /// it. `None` when no id is a network message. A batch that mixes network and other messages, or
    /// spans two threads, is refused.
    fn network_batch(
        &self,
        ids: &[MessageId],
    ) -> BridgeResult<Option<(ConversationId, MessageId)>> {
        let mut threads = HashSet::new();
        let mut carrier = false;
        for id in ids {
            match self
                .client
                .network_message_conversation(*id)
                .map_err(core_error)?
            {
                Some(thread) => {
                    threads.insert(thread);
                }
                None => carrier = true,
            }
        }
        let Some(thread) = threads.iter().next().copied() else {
            return Ok(None);
        };
        self.require_networks()?;
        if carrier || threads.len() != 1 {
            return Err(batch_refused());
        }
        let distinct = ids.iter().collect::<HashSet<_>>().len();
        let window = self
            .client
            .load_message_window(MessageWindowRequest::Refresh {
                conversation_id: thread.to_string(),
                message_ids: ids.iter().map(MessageId::to_string).collect(),
            })
            .map_err(core_error)?;
        if window.network_messages.len() != distinct {
            return Err(batch_refused());
        }
        let newest = window
            .network_messages
            .iter()
            .max_by_key(|row| watermark_key(row.sent_at_ms, &row.message_id))
            .ok_or_else(batch_refused)?;
        Ok(Some((thread, newest.message_id)))
    }

    pub fn mark_seen_scoped(
        &self,
        ids: &[String],
        conversation: Option<ConversationId>,
    ) -> BridgeResult<()> {
        if ids.len() > MAX_SEEN_IDS {
            return Err(BridgeError::new(
                "invalid-message",
                "Too many message IDs in one request.",
            ));
        }
        let parsed = ids
            .iter()
            .map(|id| {
                MessageId::from_str(id)
                    .map_err(|_| BridgeError::new("invalid-message", "The message ID is invalid."))
            })
            .collect::<BridgeResult<Vec<_>>>()?;
        // A network thread is marked by one watermark at its newest message of the batch. The main
        // window passes no conversation, so the ids themselves name the thread.
        let network_thread = match conversation {
            Some(conversation) if !self.admit_network_conversation(conversation)? => None,
            _ => self.network_batch(&parsed)?,
        };
        if let Some((thread, newest)) = network_thread {
            if conversation.is_some_and(|conversation| conversation != thread) {
                return Err(window_context_refused());
            }
            if self.mark_network_read_through(thread, newest)? {
                self.request_work();
            }
            return Ok(());
        }
        if let Some(conversation) = conversation {
            if self.admit_network_conversation(conversation)? {
                return Err(window_context_refused());
            }
            if !self
                .client
                .messages_belong_to_conversation(conversation, &parsed)
                .map_err(core_error)?
            {
                return Err(BridgeError::new(
                    "window-context",
                    "A composer window can only mark its own conversation messages as seen.",
                ));
            }
        }
        let mut changed = false;
        for id in parsed {
            changed |= self.client.mark_seen(id).map_err(core_error)?;
        }
        if changed {
            self.notify();
            self.request_work();
        }
        Ok(())
    }

    /// Encrypts a natively picked file into core-owned storage; JS receives a sanitized handle.
    pub fn prepare_attachment(&self, path: &Path) -> BridgeResult<AttachmentView> {
        let metadata = fs::metadata(path).map_err(|_| {
            BridgeError::new("attachment-local", "The selected file could not be read.")
        })?;
        if !metadata.is_file() {
            return Err(BridgeError::new(
                "attachment-local",
                "Select a regular file.",
            ));
        }
        let prefix = media::read_prefix(path).map_err(|_| {
            BridgeError::new("attachment-local", "The selected file could not be read.")
        })?;
        let media_type = media::sniff_media_type(&prefix);
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "attachment".into());
        self.prepare_attachment_with_media_type(path, media_type, &name)
    }

    /// Encrypts a trusted app-owned file using caller-supplied image metadata.
    fn prepare_attachment_with_media_type(
        &self,
        path: &Path,
        media_type: &str,
        name: &str,
    ) -> BridgeResult<AttachmentView> {
        let info = self
            .client
            .prepare_attachment(path, media_type, name)
            .map_err(core_error)?;
        let preview = media::is_previewable(media_type)
            .then(|| media::read_capped(path).and_then(|bytes| media::preview_data_url(&bytes)))
            .flatten();
        if let Some(preview) = preview.clone() {
            self.cache_preview(info.attachment_id, preview);
        }
        let mut attachment = dto::attachment_view(&info, None, preview);
        self.apply_attachment_retention_state(
            &mut attachment,
            info.attachment_id,
            &mut HashMap::new(),
        );
        Ok(attachment)
    }

    /// Encrypts pasted image bytes through the regular attachment path and removes the temporary
    /// plaintext input before returning, including if preparation fails.
    pub fn prepare_attachment_bytes(
        &self,
        bytes: &[u8],
        media_type: &str,
        name: &str,
    ) -> BridgeResult<AttachmentView> {
        let name = pasted_attachment_display_name(name, media_type);
        let temporary = self
            .data_dir
            .join(CORE_MEDIA_DIRECTORY)
            .join("tmp")
            .join(format!(
                "pasted-{}.{}",
                uuid::Uuid::new_v4(),
                pasted_extension(media_type)
            ));
        let temporary = PastedAttachmentTemporary::create(&temporary, bytes)?;
        self.prepare_attachment_with_media_type(&temporary.path, media_type, &name)
    }

    /// Retries only a locally recorded transfer failure. It never changes message state or queues
    /// a carrier command; the normal worker owns both of those durable transitions.
    pub fn retry_attachment(&self, id: &str) -> BridgeResult<()> {
        let id = AttachmentId::from_str(id)
            .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
        self.client.attachment_info(id).map_err(core_error)?;
        self.client
            .clear_draft_attachment_transfer_failure(id)
            .map_err(core_error)?;
        crate::sync::clear_download_retry(self, &id);
        let removed = self
            .transfer_errors
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&id)
            .is_some();
        if !removed {
            return Err(BridgeError::new(
                "attachment-not-retryable",
                "This attachment has no retryable transfer failure.",
            ));
        }
        self.request_work();
        Ok(())
    }

    pub fn attachment_in_conversation(
        &self,
        id: &str,
        conversation: ConversationId,
    ) -> BridgeResult<bool> {
        let id = AttachmentId::from_str(id)
            .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
        self.client
            .attachment_belongs_to_conversation(conversation, id)
            .map_err(core_error)
    }

    /// Read-only reads for plugin host methods (`plugins::data_source`). Each returns only the
    /// fields the plugin mapping needs and never writes.
    /// One page of conversation rows, sliced in SQL by the client. Per-row reads (latest message,
    /// reply context) run for the page rows only.
    pub(crate) fn plugin_conversation_page(
        &self,
        offset: usize,
        limit: usize,
    ) -> BridgeResult<PluginConversationPage> {
        let page = self
            .client
            .conversation_page(offset, limit)
            .map_err(core_error)?;
        let rows = enrich_conversation_page(&page, |item| self.plugin_conversation_row(item))?;
        Ok(PluginConversationPage {
            rows,
            total: usize::try_from(page.total).unwrap_or(usize::MAX),
        })
    }

    fn plugin_conversation_row(
        &self,
        item: &peppy_client_core::ConversationSummary,
    ) -> BridgeResult<PluginConversationRow> {
        let latest = self
            .client
            .latest_message(item.conversation_id)
            .map_err(core_error)?;
        let group = self
            .client
            .mms_reply_context(item.conversation_id)
            .is_ok_and(|context| context.recipients.len() > 1);
        let title = latest
            .as_ref()
            .map(dto::counterpart)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Conversation".into());
        Ok(PluginConversationRow {
            id: item.conversation_id.to_string(),
            title,
            unread: item.unread_count,
            group,
        })
    }

    /// The newest `limit` messages of a conversation, oldest first, with `has_more` for older ones.
    pub(crate) fn newest_history_page(
        &self,
        conversation_id: &str,
        limit: usize,
    ) -> BridgeResult<HistoryPage> {
        let conversation = ConversationId::from_str(conversation_id)
            .map_err(|_| BridgeError::new("invalid-request", "The conversation ID is invalid."))?;
        let page = self
            .client
            .messages_page(conversation, None, limit)
            .map_err(core_error)?;
        let (mut budget, mut hydration) = (MAX_PREVIEWS_PER_SNAPSHOT, DeferredHydration::default());
        let messages = self.message_views(page.messages, &mut budget, &mut hydration, None)?;
        Ok(HistoryPage {
            conversation_id: conversation.to_string(),
            messages,
            has_more: page.has_more,
        })
    }

    /// One message for a clicked message action. `None` when the message is missing or belongs to
    /// another conversation than `conversation_id`.
    pub(crate) fn plugin_message(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> BridgeResult<Option<dto::MessageView>> {
        let conversation = ConversationId::from_str(conversation_id)
            .map_err(|_| BridgeError::new("invalid-request", "The conversation ID is invalid."))?;
        let id = MessageId::from_str(message_id)
            .map_err(|_| BridgeError::new("invalid-request", "The message ID is invalid."))?;
        let Some(message) = self.client.message_by_id(id).map_err(core_error)? else {
            return Ok(None);
        };
        if message.payload.record.conversation_id != conversation {
            return Ok(None);
        }
        let (mut budget, mut hydration) = (MAX_PREVIEWS_PER_SNAPSHOT, DeferredHydration::default());
        Ok(self
            .message_views(vec![message], &mut budget, &mut hydration, None)?
            .into_iter()
            .next())
    }

    /// Contact hits for a plugin search. Contact search only; message text is never read here.
    pub(crate) fn contact_search_hits(
        &self,
        query: &str,
        limit: usize,
    ) -> BridgeResult<Vec<peppy_client_core::LocalSearchHit>> {
        let page = self
            .client
            .search_local(peppy_client_core::LocalSearchRequest {
                query: query.to_owned(),
                kind: Some(peppy_client_core::SearchKind::Contact),
                cursor: None,
                limit: Some(limit),
            })
            .map_err(core_error)?;
        Ok(page.items)
    }

    /// Phone-rule reads and writes for plugin host methods (`plugins::phone`). Each is a thin
    /// call over the client; the broker decides who may ask.
    pub(crate) fn phone_rule_gateways(
        &self,
    ) -> Result<Vec<peppy_client_core::DeviceId>, peppy_client_core::Error> {
        self.client.phone_rule_gateways()
    }

    /// The live sets this desktop wrote, as `(gateway, plugin id)`.
    pub(crate) fn phone_rule_sets_written(
        &self,
    ) -> Result<Vec<(peppy_client_core::DeviceId, String)>, peppy_client_core::Error> {
        self.client.phone_rule_sets_written()
    }

    pub(crate) fn phone_rule_gateway_names(&self) -> std::collections::HashMap<String, String> {
        self.gateways()
            .0
            .into_iter()
            .map(|gateway| (gateway.id, gateway.name))
            .collect()
    }

    pub(crate) fn phone_rule_set(
        &self,
        gateway: peppy_client_core::DeviceId,
        plugin_id: &str,
    ) -> Result<Option<peppy_client_core::phone_rules::PhoneRuleSetView>, peppy_client_core::Error>
    {
        self.client.phone_rule_set(gateway, plugin_id)
    }

    pub(crate) fn set_phone_rule_set(
        &self,
        gateway: peppy_client_core::DeviceId,
        plugin_id: &str,
        plugin_name: &str,
        rules: &peppy_phone_rules::RuleSet,
        now_ms: i64,
    ) -> Result<peppy_client_core::phone_rules::PhoneRuleWrite, peppy_client_core::Error> {
        self.client
            .set_phone_rule_set(gateway, plugin_id, plugin_name, rules, now_ms)
    }

    pub(crate) fn withdraw_phone_rule_set(
        &self,
        gateway: peppy_client_core::DeviceId,
        plugin_id: &str,
        now_ms: i64,
    ) -> Result<bool, peppy_client_core::Error> {
        self.client
            .withdraw_phone_rule_set(gateway, plugin_id, now_ms)
    }

    pub(crate) fn withdraw_phone_rule_sets(
        &self,
        plugin_id: &str,
        now_ms: i64,
    ) -> Result<u32, peppy_client_core::Error> {
        self.client.withdraw_phone_rule_sets(plugin_id, now_ms)
    }

    pub(crate) fn phone_rule_matches(
        &self,
        gateway: peppy_client_core::DeviceId,
        plugin_id: &str,
        before: Option<(i64, uuid::Uuid)>,
        limit: u32,
    ) -> Result<Vec<peppy_client_core::phone_rules::PhoneRuleMatchRecord>, peppy_client_core::Error>
    {
        self.client
            .phone_rule_matches(gateway, plugin_id, before, limit)
    }

    /// Whether an attachment is part of a message in any conversation. Orphans and contact photos
    /// are not.
    pub(crate) fn attachment_in_any_message(&self, id: &str) -> BridgeResult<bool> {
        let id = AttachmentId::from_str(id)
            .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
        self.client
            .attachment_belongs_to_any_message(id)
            .map_err(core_error)
    }

    /// The media type and plaintext of a verified local attachment no larger than `max_bytes`.
    /// `None` when the attachment is not local or is larger than the cap.
    pub(crate) fn attachment_plaintext(
        &self,
        id: &str,
        max_bytes: u64,
    ) -> BridgeResult<Option<(String, Vec<u8>)>> {
        use std::io::Read as _;

        let id = AttachmentId::from_str(id)
            .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
        self.check_attachment_distribution(id)?;
        let info = self.client.attachment_info(id).map_err(core_error)?;
        if !info.state.is_local() || info.plaintext_bytes > max_bytes {
            return Ok(None);
        }
        let plaintext = self.client.open_native_plaintext(id).map_err(core_error)?;
        let unreadable = || {
            BridgeError::new(
                "attachment-unavailable",
                "The attachment could not be read.",
            )
        };
        let mut file = fs::File::open(plaintext.path()).map_err(|_| unreadable())?;
        let mut bytes = Vec::new();
        file.by_ref()
            .take(max_bytes + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| unreadable())?;
        if bytes.len() as u64 > max_bytes {
            return Ok(None);
        }
        Ok(Some((info.media_type, bytes)))
    }

    pub fn save_attachment(&self, id: &str, destination: &Path) -> BridgeResult<()> {
        let id = AttachmentId::from_str(id)
            .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
        self.check_attachment_distribution(id)?;
        let info = self.client.attachment_info(id).map_err(core_error)?;
        if !info.state.is_local() {
            return Err(BridgeError::new(
                "attachment-unavailable",
                "This attachment is not verified and ready to save.",
            ));
        }
        let plaintext = self.client.open_native_plaintext(id).map_err(core_error)?;
        crate::fsutil::copy_new_atomic(plaintext.path(), destination, info.plaintext_bytes).map_err(
            |error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    BridgeError::new(
                        "attachment-save-name-conflict",
                        "A file with that name already exists. Choose another name.",
                    )
                } else {
                    BridgeError::new(
                        "attachment-save",
                        "The attachment could not be saved safely.",
                    )
                }
            },
        )
    }

    fn cache_preview(&self, id: AttachmentId, preview: String) {
        let mut cache = self
            .previews
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        cache.insert(id, Some(preview));
    }

    #[cfg(test)]
    pub(crate) fn cached_preview(&self, id: &AttachmentId) -> Option<Option<String>> {
        self.previews
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(id)
    }

    pub(crate) fn cached_avatar(&self, id: &AttachmentId) -> Option<Option<String>> {
        self.avatars
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(id)
    }

    pub(crate) fn cache_avatar(&self, id: AttachmentId, avatar: Option<String>) {
        self.avatars
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(id, avatar);
    }

    pub(crate) fn invalidate_cached_attachment(&self, id: &AttachmentId) {
        self.previews
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(id);
        self.avatars
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(id);
    }

    fn preview_source<'a>(
        original: &'a AttachmentInfo,
        metadata: Option<&'a MediaMetadata>,
    ) -> Option<(&'a AttachmentInfo, PreviewSlot)> {
        metadata
            .and_then(|metadata| metadata.thumbnail.as_ref())
            .filter(|thumbnail| {
                thumbnail.state.is_local() && media::is_previewable(&thumbnail.media_type)
            })
            .map(|thumbnail| (thumbnail, PreviewSlot::Thumbnail))
            .or_else(|| {
                (original.state.is_local() && media::is_previewable(&original.media_type))
                    .then_some((original, PreviewSlot::Original))
            })
    }

    /// Reads one local source into the bounded preview cache. Failed reads are deliberately not
    /// cached: a transient plaintext/read failure can recover after the cooldown.
    fn hydrate_preview_source(
        &self,
        source: &AttachmentInfo,
        budget: &mut usize,
        hydration: &mut DeferredHydration,
        eligible: bool,
    ) -> Option<String> {
        if self
            .check_attachment_distribution(source.attachment_id)
            .is_err()
        {
            return None;
        }
        let mut cache = self
            .previews
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(Some(preview)) = cache.get(&source.attachment_id) {
            return Some(preview);
        }
        if !eligible || *budget == 0 {
            hydration.eligible_remain |= eligible;
            return None;
        }
        if cache.cooling_down(&source.attachment_id) {
            return None;
        }
        if source.plaintext_bytes > media::MAX_IMAGE_SOURCE_BYTES {
            return None;
        }
        *budget -= 1;
        drop(cache);

        let preview = self
            .client
            .open_native_plaintext(source.attachment_id)
            .ok()
            .and_then(|file| media::read_capped(file.path()))
            .and_then(|bytes| media::preview_data_url(&bytes));
        let mut cache = self
            .previews
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(preview) = preview {
            cache.insert(source.attachment_id, Some(preview.clone()));
            hydration.hydrated += 1;
            Some(preview)
        } else {
            cache.record_failure(source.attachment_id);
            None
        }
    }

    fn apply_attachment_preview(
        &self,
        attachment: &mut AttachmentView,
        info: &AttachmentInfo,
        metadata: Option<&MediaMetadata>,
        budget: &mut usize,
        hydration: &mut DeferredHydration,
        eligible: bool,
    ) {
        let Some((source, slot)) = Self::preview_source(info, metadata) else {
            return;
        };
        let preview = self.hydrate_preview_source(source, budget, hydration, eligible);
        match slot {
            PreviewSlot::Thumbnail => {
                if let Some(thumbnail) = attachment
                    .media_meta
                    .as_mut()
                    .and_then(|metadata| metadata.thumbnail.as_mut())
                {
                    thumbnail.preview_url = preview;
                }
            }
            PreviewSlot::Original => attachment.preview_url = preview,
        }
    }

    /// Projects core-owned retention availability once per attachment ID. A query failure keeps
    /// the optional fields absent so older/core-unavailable states retain normal download UX.
    fn apply_attachment_retention_state(
        &self,
        attachment: &mut AttachmentView,
        id: AttachmentId,
        states: &mut HashMap<
            AttachmentId,
            Option<peppy_desktop_api::attachment_retention::AttachmentRetentionStateDto>,
        >,
    ) {
        let state = states.entry(id).or_insert_with(|| {
            self.client
                .attachment_retention_state(id)
                .ok()
                .map(dto::attachment_retention_state_dto)
        });
        if let Some(state) = state {
            attachment.remote_state = Some(state.remote);
            attachment.local_available = Some(state.local_available);
        }
    }

    /// Hydrates one original attachment's local preview for a visible native tile. This never
    /// schedules a download and returns the original attachment view, not a thumbnail view.
    pub fn hydrate_media_preview(
        &self,
        message_id: &str,
        original_id: &str,
    ) -> BridgeResult<AttachmentView> {
        let message_id = MessageId::from_str(message_id)
            .map_err(|_| BridgeError::new("invalid-message", "The message ID is invalid."))?;
        let original_id = AttachmentId::from_str(original_id)
            .map_err(|_| BridgeError::new("invalid-attachment", "The attachment ID is invalid."))?;
        let message = self
            .client
            .message_by_id(message_id)
            .map_err(core_error)?
            .ok_or_else(|| BridgeError::new("not-found", "The message was not found."))?;
        if !message
            .payload
            .record
            .attachments
            .iter()
            .any(|attachment| attachment.attachment_id == original_id)
        {
            return Err(BridgeError::new(
                "not-found",
                "The message does not reference this media attachment.",
            ));
        }
        let info = self
            .client
            .attachment_info(original_id)
            .map_err(core_error)?;
        let metadata = self
            .client
            .message_attachment_media_metadata(message_id, original_id)
            .map_err(core_error)?;
        let mut attachment = dto::snapshot_attachment_view(
            &info,
            self.transfer_errors
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .get(&original_id)
                .cloned(),
            self.client.deferred_media_status(original_id),
        );
        let mut retention_states = HashMap::new();
        self.apply_attachment_retention_state(&mut attachment, original_id, &mut retention_states);
        if let Some(metadata) = metadata.as_ref() {
            attachment.media_meta = Some(Box::new(dto::media_metadata_view(metadata.clone())));
        }
        let mut budget = 1;
        self.apply_attachment_preview(
            &mut attachment,
            &info,
            metadata.as_ref(),
            &mut budget,
            &mut DeferredHydration::default(),
            true,
        );
        Ok(attachment)
    }

    /// Resolves the message's durable conversation identity for native window scope checks.
    pub fn media_preview_message_conversation(&self, message_id: &str) -> BridgeResult<String> {
        let message_id = MessageId::from_str(message_id)
            .map_err(|_| BridgeError::new("invalid-message", "The message ID is invalid."))?;
        let message = self
            .client
            .message_by_id(message_id)
            .map_err(core_error)?
            .ok_or_else(|| BridgeError::new("not-found", "The message was not found."))?;
        let source = message.payload.record.conversation_id;
        Ok(self
            .redirected_conversation(source)?
            .unwrap_or(source)
            .to_string())
    }

    fn attachment_views(
        &self,
        message: &Message,
        budget: &mut usize,
        hydration: &mut DeferredHydration,
        eligible: Option<&HashSet<AttachmentId>>,
        retention_states: &mut HashMap<
            AttachmentId,
            Option<peppy_desktop_api::attachment_retention::AttachmentRetentionStateDto>,
        >,
    ) -> Vec<AttachmentView> {
        let errors = self
            .transfer_errors
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        message
            .payload
            .record
            .attachments
            .iter()
            .map(|reference| {
                let id = reference.attachment_id;
                let Ok(info) = self.client.attachment_info(id) else {
                    return AttachmentView {
                        id: id.to_string(),
                        name: "Attachment".into(),
                        media_type: "application/octet-stream".into(),
                        byte_size: 0,
                        state: dto::AttachmentStateDto::Pending,
                        error: None,
                        preview_url: None,
                        transfer: Some(dto::AttachmentTransfer::Download),
                        retryable: None,
                        media_hold: None,
                        media_meta: None,
                        remote_state: None,
                        local_available: None,
                        draft_state: None,
                        index: None,
                        rcs_state: None,
                        rcs_send_status: None,
                    };
                };
                let media_metadata = self
                    .client
                    .message_attachment_media_metadata(message.payload.record.message_id, id)
                    .ok()
                    .flatten();
                let mut attachment = dto::snapshot_attachment_view(
                    &info,
                    errors.get(&id).cloned(),
                    self.client.deferred_media_status(id),
                );
                self.apply_attachment_retention_state(&mut attachment, id, retention_states);
                if let Some(metadata) = media_metadata {
                    attachment.media_meta =
                        Some(Box::new(dto::media_metadata_view(metadata.clone())));
                    self.apply_attachment_preview(
                        &mut attachment,
                        &info,
                        Some(&metadata),
                        budget,
                        hydration,
                        eligible.is_none_or(|ids| ids.contains(&id)),
                    );
                } else {
                    self.apply_attachment_preview(
                        &mut attachment,
                        &info,
                        None,
                        budget,
                        hydration,
                        eligible.is_none_or(|ids| ids.contains(&id)),
                    );
                }
                attachment
            })
            .collect()
    }

    fn message_views(
        &self,
        messages: Vec<Message>,
        budget: &mut usize,
        hydration: &mut DeferredHydration,
        eligible: Option<&HashSet<AttachmentId>>,
    ) -> BridgeResult<Vec<dto::MessageView>> {
        let mut retention_states = HashMap::new();
        let revoked = self.revoked_devices();
        let page: Vec<&Message> = messages.iter().collect();
        let replies =
            dto::rcs_receive::page_reply_summaries(&self.client, &page).map_err(core_error)?;
        messages
            .iter()
            .map(|message| {
                dto::rcs_receive::message_view_in_page(
                    &self.client,
                    message,
                    self.attachment_views(
                        message,
                        budget,
                        hydration,
                        eligible,
                        &mut retention_states,
                    ),
                    &revoked,
                    &replies,
                )
                .map_err(core_error)
            })
            .collect()
    }

    pub fn history_page(
        &self,
        conversation_id: &str,
        before_message_id: &str,
    ) -> BridgeResult<HistoryPage> {
        let conversation = ConversationId::from_str(conversation_id)
            .map_err(|_| BridgeError::new("invalid-request", "The conversation ID is invalid."))?;
        let anchor = MessageId::from_str(before_message_id)
            .map_err(|_| BridgeError::new("invalid-request", "The message ID is invalid."))?;
        if self.admit_network_conversation(conversation)? {
            let window = peppy_desktop_api::networks::network_message_window(
                &self.client,
                MessageWindowRequest::Older {
                    conversation_id: conversation.to_string(),
                    message_id: anchor.to_string(),
                },
            )
            .map_err(core_error)?;
            return Ok(HistoryPage {
                conversation_id: conversation.to_string(),
                messages: window.messages,
                has_more: window.has_older,
            });
        }
        let page = self
            .client
            .messages_page(conversation, Some(anchor), INITIAL_HISTORY_MESSAGES)
            .map_err(core_error)?;
        let (mut budget, mut hydration) = (MAX_PREVIEWS_PER_SNAPSHOT, DeferredHydration::default());
        let messages = self.message_views(page.messages, &mut budget, &mut hydration, None)?;
        Ok(HistoryPage {
            conversation_id: conversation.to_string(),
            messages,
            has_more: page.has_more,
        })
    }

    pub fn message_window(
        &self,
        input: peppy_desktop_api::MessageWindowRequestView,
    ) -> BridgeResult<peppy_desktop_api::MessageWindowView<dto::MessageView>> {
        let request: MessageWindowRequest = input.into();
        if let Ok(conversation) = ConversationId::from_str(window_conversation(&request)) {
            if self.admit_network_conversation(conversation)? {
                return peppy_desktop_api::networks::network_message_window(&self.client, request)
                    .map_err(core_error);
            }
        }
        let window = self
            .client
            .load_message_window(request)
            .map_err(core_error)?;
        let mut budget = MAX_PREVIEWS_PER_SNAPSHOT;
        let mut hydration = DeferredHydration::default();
        let messages = self.message_views(window.messages, &mut budget, &mut hydration, None)?;
        Ok(peppy_desktop_api::MessageWindowView {
            conversation_id: window.conversation_id,
            messages,
            has_older: window.has_older,
            has_newer: window.has_newer,
        })
    }

    pub fn media_page(
        &self,
        conversation: ConversationId,
        cursor: Option<&MediaCursor>,
        limit: usize,
    ) -> BridgeResult<peppy_desktop_api::MediaPageView> {
        if !(1..=100).contains(&limit) {
            return Err(BridgeError::new(
                "invalid-request",
                "The media page size is invalid.",
            ));
        }
        if self.admit_network_conversation(conversation)? {
            return self.network_media_page(conversation, cursor, limit);
        }
        let page = self
            .client
            .media_page(conversation, cursor, limit.min(MAX_PREVIEWS_PER_SNAPSHOT))
            .map_err(core_error)?;
        let mut budget = MAX_PREVIEWS_PER_SNAPSHOT;
        let mut hydration = DeferredHydration::default();
        let mut retention_states = HashMap::new();
        let previews = page
            .items
            .iter()
            .map(|item| -> BridgeResult<_> {
                let mut attachment = dto::attachment_view_with_media_status(
                    &item.attachment,
                    None,
                    None,
                    self.client
                        .deferred_media_status(item.attachment.attachment_id)
                        .map_err(core_error)?,
                );
                self.apply_attachment_retention_state(
                    &mut attachment,
                    item.attachment.attachment_id,
                    &mut retention_states,
                );
                if let Some(metadata) = item.media_meta.as_ref() {
                    attachment.media_meta =
                        Some(Box::new(dto::media_metadata_view(metadata.clone())));
                }
                self.apply_attachment_preview(
                    &mut attachment,
                    &item.attachment,
                    item.media_meta.as_ref(),
                    &mut budget,
                    &mut hydration,
                    true,
                );
                Ok(attachment)
            })
            .collect::<BridgeResult<Vec<_>>>()?;
        let mut view = peppy_desktop_api::media_page_view_with_media_status(&self.client, page)
            .map_err(core_error)?;
        for (item, attachment) in view.items.iter_mut().zip(previews) {
            item.attachment.preview_url = attachment.preview_url;
            if let (Some(media_meta), Some(preview_meta)) =
                (item.media_meta.as_mut(), attachment.media_meta.as_deref())
            {
                if let (Some(thumbnail), Some(preview_thumbnail)) = (
                    media_meta.thumbnail.as_mut(),
                    preview_meta.thumbnail.as_ref(),
                ) {
                    thumbnail.preview_url = preview_thumbnail.preview_url.clone();
                }
            }
        }
        Ok(view)
    }

    /// The Media tab's page for a network conversation: the attachments of its messages, newest
    /// first. Pages are whole messages, so a page can hold more than `limit` items. Previews and
    /// downloads of network media are not wired yet; each item carries the message's attachment view.
    fn network_media_page(
        &self,
        conversation: ConversationId,
        cursor: Option<&MediaCursor>,
        limit: usize,
    ) -> BridgeResult<peppy_desktop_api::MediaPageView> {
        let mut before = cursor.map(|cursor| (cursor.sort_at_ms, cursor.local_order));
        let mut items = Vec::new();
        let mut next_cursor = None;
        let mut scanned_pages = 0;
        'pages: loop {
            let rows = self
                .client
                .network_messages_page(conversation, before, NETWORK_MEDIA_SCAN_PAGE)
                .map_err(core_error)?;
            let Some(last) = rows.last() else {
                break;
            };
            let full = rows.len() == NETWORK_MEDIA_SCAN_PAGE as usize;
            for (index, row) in rows.iter().enumerate() {
                items.extend(network_media_items(row));
                if items.len() >= limit {
                    if index + 1 < rows.len() || full {
                        next_cursor = Some(network_media_cursor(row, 0));
                    }
                    break 'pages;
                }
            }
            if !full {
                break;
            }
            scanned_pages += 1;
            if scanned_pages == NETWORK_MEDIA_MAX_SCAN_PAGES {
                next_cursor = Some(network_media_cursor(last, 0));
                break;
            }
            before = Some((last.sent_at_ms, last.local_order));
        }
        Ok(peppy_desktop_api::MediaPageView { items, next_cursor })
    }

    /// The next page of network media strictly newer than `cursor`, oldest first. The page is whole
    /// messages and stops at the first message that reaches `limit` items; `next_cursor` names it.
    fn network_media_newer(
        &self,
        conversation: ConversationId,
        cursor: &MediaCursor,
        limit: usize,
    ) -> BridgeResult<peppy_desktop_api::MediaPageView> {
        let window = self
            .client
            .load_message_window(MessageWindowRequest::Newer {
                conversation_id: conversation.to_string(),
                message_id: cursor.message_id.to_string(),
            })
            .map_err(core_error)?;
        let rows = &window.network_messages;
        let mut items = Vec::new();
        let mut next_cursor = None;
        for (index, row) in rows.iter().enumerate() {
            items.extend(network_media_items(row));
            if items.len() >= limit {
                if index + 1 < rows.len() || window.has_newer {
                    next_cursor = Some(network_media_cursor(row, 0));
                }
                break;
            }
        }
        if items.len() < limit && window.has_newer {
            next_cursor = rows.last().map(|row| network_media_cursor(row, 0));
        }
        Ok(peppy_desktop_api::MediaPageView { items, next_cursor })
    }

    /// The lightbox window around a network attachment: the attachments of the messages around its
    /// message. Newer pages continue from `newer_cursor`, the window's newest message.
    fn network_media_around(
        &self,
        conversation: ConversationId,
        attachment: AttachmentId,
        message: MessageId,
    ) -> BridgeResult<peppy_desktop_api::MediaPageAroundView> {
        let window = self
            .client
            .load_message_window(MessageWindowRequest::Around {
                conversation_id: conversation.to_string(),
                message_id: message.to_string(),
            })
            .map_err(core_error)?;
        let mut items: Vec<_> = window
            .network_messages
            .iter()
            .flat_map(network_media_items)
            .collect();
        let (message_id, attachment_id) = (message.to_string(), attachment.to_string());
        let target_index = items
            .iter()
            .position(|item| item.message_id == message_id && item.attachment.id == attachment_id)
            .ok_or_else(|| {
                BridgeError::new("not-found", "The requested stored item was not found.")
            })?;
        let newer = items.split_off(target_index + 1);
        let target = items.pop().ok_or_else(BridgeError::host_state)?;
        let older = items.into_iter().rev().collect();
        let older_cursor = window
            .has_older
            .then(|| {
                window
                    .network_messages
                    .first()
                    .map(|row| network_media_cursor(row, 0))
            })
            .flatten();
        // Newer pages start after the window's newest message.
        let newer_cursor = window
            .has_newer
            .then(|| {
                window
                    .network_messages
                    .last()
                    .map(|row| network_media_cursor(row, 0))
            })
            .flatten();
        Ok(peppy_desktop_api::MediaPageAroundView {
            target,
            newer,
            older,
            newer_cursor,
            older_cursor,
        })
    }

    pub fn media_page_around(
        &self,
        conversation: ConversationId,
        attachment: AttachmentId,
        message: Option<MessageId>,
        limit: usize,
    ) -> BridgeResult<peppy_desktop_api::MediaPageAroundView> {
        if !(1..=100).contains(&limit) {
            return Err(BridgeError::new(
                "invalid-request",
                "The media page size is invalid.",
            ));
        }
        if self.admit_network_conversation(conversation)? {
            let message = message.ok_or_else(|| {
                BridgeError::new("not-found", "The requested stored item was not found.")
            })?;
            return self.network_media_around(conversation, attachment, message);
        }
        let page = match message {
            Some(message) => {
                self.client
                    .media_page_around_at(conversation, message, attachment, limit)
            }
            None => self
                .client
                .media_page_around(conversation, attachment, limit),
        }
        .map_err(core_error)?;
        peppy_desktop_api::media_page_around_view_with_media_status(&self.client, page)
            .map_err(core_error)
    }

    pub fn media_page_newer(
        &self,
        conversation: ConversationId,
        cursor: &MediaCursor,
        limit: usize,
    ) -> BridgeResult<peppy_desktop_api::MediaPageView> {
        if !(1..=100).contains(&limit) {
            return Err(BridgeError::new(
                "invalid-request",
                "The media page size is invalid.",
            ));
        }
        if self.admit_network_conversation(conversation)? {
            return self.network_media_newer(conversation, cursor, limit);
        }
        let page = self
            .client
            .media_page_newer(conversation, cursor, limit)
            .map_err(core_error)?;
        peppy_desktop_api::media_page_view_with_media_status(&self.client, page).map_err(core_error)
    }

    /// Builds the sanitized UI snapshot and reports deferred preview hydration progress.
    pub fn snapshot(
        &self,
        requested: Option<&str>,
        history_from_message_id: Option<&str>,
        head: Head,
        origin: Option<String>,
        notification_preferences: NotificationPreferences,
    ) -> BridgeResult<(Snapshot, DeferredHydration)> {
        self.snapshot_with_metadata_only(
            requested,
            history_from_message_id,
            head,
            origin,
            notification_preferences,
            false,
        )
    }

    pub fn snapshot_with_metadata_only(
        &self,
        requested: Option<&str>,
        history_from_message_id: Option<&str>,
        head: Head,
        origin: Option<String>,
        notification_preferences: NotificationPreferences,
        metadata_only: bool,
    ) -> BridgeResult<(Snapshot, DeferredHydration)> {
        self.snapshot_projected(
            history_from_message_id,
            head,
            origin,
            notification_preferences,
            SnapshotScope::All(requested),
            ProjectionMode {
                metadata_only,
                bounded_history: false,
                cached_media_only: false,
            },
        )
    }

    fn load_active_carrier_messages(
        &self,
        conversation_id: ConversationId,
        history_from_message_id: Option<&str>,
        bounded_history: bool,
    ) -> BridgeResult<(Vec<Message>, bool)> {
        if let Some(anchor) = history_from_message_id {
            let anchor = MessageId::from_str(anchor)
                .map_err(|_| BridgeError::new("invalid-request", "The message ID is invalid."))?;
            let anchored = self
                .client
                .messages_page(conversation_id, Some(anchor), 1)
                .and_then(|older| {
                    let has_more = !older.messages.is_empty();
                    if bounded_history {
                        self.client
                            .messages_since_bounded(
                                conversation_id,
                                anchor,
                                peppy_client_core::MAX_HISTORY_PAGE,
                            )
                            .map(|messages| messages.map(|messages| (messages, has_more)))
                    } else {
                        self.client
                            .messages_since(conversation_id, anchor)
                            .map(|messages| Some((messages, has_more)))
                    }
                });
            match anchored {
                Ok(Some(result)) => return Ok(result),
                Ok(None) => {}
                Err(peppy_client_core::Error::InvalidRequest("history anchor")) => {}
                Err(error) => return Err(core_error(error)),
            }
        }
        self.client
            .messages_page(conversation_id, None, INITIAL_HISTORY_MESSAGES)
            .map(|page| (page.messages, page.has_more))
            .map_err(core_error)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_carrier_row(
        &self,
        row: &peppy_client_core::ConversationProjectionRow,
        draft: Option<(&peppy_client_core::ComposeDraft, bool)>,
        active_history: Option<Option<&str>>,
        bounded_history: bool,
        reaction_gateways: &[GatewayView],
        hydration_state: (&mut usize, &mut DeferredHydration),
        tie_index: usize,
    ) -> BridgeResult<EstablishedRow<ConversationView>> {
        let (budget, hydration) = hydration_state;
        let conversation = &row.summary;
        let last = row.latest.as_ref();
        let (draft_ref, compose_intent) = match draft {
            Some((d, is_new)) => (Some(d), is_new),
            None => (None, false),
        };
        let draft_only = compose_intent && last.is_none();
        let name = last
            .map(latest_counterpart)
            .or_else(|| draft_ref.map(|d| d.recipients.join(", ")))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Conversation".into());
        let preview = last
            .map(|m| {
                if m.body.is_empty() && m.has_attachments {
                    "Attachment".into()
                } else {
                    m.body.clone()
                }
            })
            .unwrap_or_default();
        let (message_views, has_older_messages) = match active_history {
            Some(history_anchor) => {
                let (messages, has_more) = self.load_active_carrier_messages(
                    conversation.conversation_id,
                    history_anchor,
                    bounded_history,
                )?;
                let eligible = snapshot_preview_ids(&messages);
                (
                    self.message_views(messages, budget, hydration, Some(&eligible))?,
                    Some(has_more),
                )
            }
            None => (Vec::new(), None),
        };
        let (rcs_encryption, rcs_history_gap) =
            rcs_conversation_flags(Ok(row.rcs_metadata.clone()));
        let reactions = peppy_desktop_api::reactions::conversation_reactions(
            conversation,
            reaction_gateways,
            draft_ref.and_then(|d| d.route.as_ref()),
        );
        let mut group =
            peppy_desktop_api::conversation_group_view(&self.client, conversation.conversation_id)
                .map_err(core_error)?;
        if let Some(group) = &mut group {
            group.can_change_members = group.can_change_members
                && self.group_member_owner_available(
                    conversation.conversation_id,
                    reaction_gateways,
                )?;
        }
        Ok(EstablishedRow {
            pinned: conversation.pinned,
            own_key: row.activity_ms,
            id: conversation.conversation_id,
            tie: (0, tie_index, String::new()),
            view: ConversationView {
                source: None,
                id: conversation.conversation_id.to_string(),
                name,
                preview,
                unread: conversation.unread_count,
                messages: message_views,
                has_older_messages,
                participants: row.mms_recipients.clone(),
                recipientless_draft: false,
                draft_only,
                compose_intent,
                pinned: conversation.pinned,
                folder: conversation.folder,
                folder_reason: conversation.folder_reason,
                unblock: conversation.unblock,
                can_unblock: conversation.can_unblock,
                rcs_encryption,
                rcs_history_gap,
                group,
                reaction_support: Some(reactions.support),
                reaction_gateway_id: reactions.gateway_id,
            },
        })
    }

    fn snapshot_projected(
        &self,
        history_from_message_id: Option<&str>,
        mut head: Head,
        origin: Option<String>,
        notification_preferences: NotificationPreferences,
        scope: SnapshotScope<'_>,
        mode: ProjectionMode,
    ) -> BridgeResult<(Snapshot, DeferredHydration)> {
        let ProjectionMode {
            metadata_only,
            bounded_history,
            cached_media_only,
        } = mode;
        let mut requested = match scope {
            SnapshotScope::All(requested) => requested,
            SnapshotScope::Conversation { requested, .. } => Some(requested),
        };
        if !self.networks_shown() {
            if let Some(id) = requested.and_then(|id| ConversationId::from_str(id).ok()) {
                if self
                    .client
                    .network_conversation_exists(id)
                    .map_err(core_error)?
                {
                    match scope {
                        SnapshotScope::Conversation {
                            allow_redirect: false,
                            ..
                        } => self.require_networks()?,
                        SnapshotScope::Conversation {
                            allow_redirect: true,
                            ..
                        } => {
                            return Err(BridgeError::new(
                                "not-found",
                                "The requested stored item was not found.",
                            ));
                        }
                        SnapshotScope::All(_) => {
                            // A stale main-window selection must not prevent the inbox from loading.
                            requested = None;
                        }
                    }
                }
            }
            if let Some(pinned) = head.pinned_conversation_ids.as_mut() {
                let mut visible = Vec::with_capacity(pinned.len());
                for id in pinned.drain(..) {
                    let network = match ConversationId::from_str(&id) {
                        Ok(id) => self
                            .client
                            .network_conversation_exists(id)
                            .map_err(core_error)?,
                        Err(_) => false,
                    };
                    if !network {
                        visible.push(id);
                    }
                }
                *pinned = visible;
            }
        }
        let (reaction_gateways, _) = self.gateways();
        let (mut budget, mut hydration) = (
            if cached_media_only {
                0
            } else {
                MAX_PREVIEWS_PER_SNAPSHOT
            },
            DeferredHydration::default(),
        );
        let (
            views,
            active,
            explicitly_requested,
            requested_conversation,
            requested_redirect,
            draft,
            notification_snapshot,
            contacts,
        ) = match scope {
            SnapshotScope::Conversation {
                requested: scoped_requested,
                allow_redirect,
            } => {
                let not_found =
                    || BridgeError::new("not-found", "The requested stored item was not found.");
                let requested_id =
                    ConversationId::from_str(scoped_requested).map_err(|_| not_found())?;
                let mut carrier_row = self
                    .client
                    .single_conversation_projection(requested_id)
                    .map_err(core_error)?;
                let mut network_row = if carrier_row.is_none() && self.networks_shown() {
                    peppy_desktop_api::networks::network_conversation(&self.client, requested_id)
                        .map_err(core_error)?
                } else {
                    None
                };
                let (active_id, requested_redirect, preloaded_draft) =
                    if carrier_row.is_some() || network_row.is_some() {
                        (requested_id, None, None)
                    } else {
                        let redirected_target = self.redirected_conversation(requested_id)?;
                        let mut target_carrier = None;
                        let mut target_network = None;
                        if let Some(target) = redirected_target {
                            target_carrier = self
                                .client
                                .single_conversation_projection(target)
                                .map_err(core_error)?;
                            if target_carrier.is_none() && self.networks_shown() {
                                target_network = peppy_desktop_api::networks::network_conversation(
                                    &self.client,
                                    target,
                                )
                                .map_err(core_error)?;
                            }
                        }
                        if let Some(target) = redirected_target
                            .filter(|_| target_carrier.is_some() || target_network.is_some())
                        {
                            if !allow_redirect && target != requested_id {
                                return Err(not_found());
                            }
                            carrier_row = target_carrier;
                            network_row = target_network;
                            let redirect = (target != requested_id).then(|| {
                                peppy_desktop_api::RequestedRedirect {
                                    from: requested_id.to_string(),
                                    to: target.to_string(),
                                }
                            });
                            (target, redirect, None)
                        } else {
                            let draft_entry = self
                                .client
                                .compose_draft_for_conversation(requested_id)
                                .map_err(core_error)?;
                            if draft_entry.is_none() {
                                return Err(not_found());
                            }
                            (requested_id, None, draft_entry)
                        }
                    };
                let active_draft = match preloaded_draft {
                    Some(entry) => Some(entry),
                    None => self
                        .client
                        .compose_draft_for_conversation(active_id)
                        .map_err(core_error)?,
                };
                let is_network = network_row.is_some();
                let mut views = Vec::with_capacity(1);
                if let Some(row) = carrier_row.as_ref() {
                    let active_history = (!metadata_only).then_some(history_from_message_id);
                    let built = self.build_carrier_row(
                        row,
                        active_draft.as_ref().map(|(d, is_new)| (d, *is_new)),
                        active_history,
                        bounded_history,
                        &reaction_gateways,
                        (&mut budget, &mut hydration),
                        0,
                    )?;
                    views.push(built.view);
                } else if let Some(mut row) = network_row {
                    let network_pins = self.pin_states(&[active_id])?;
                    let (pinned, folder) = network_pins
                        .get(&active_id)
                        .copied()
                        .unwrap_or((false, ConversationFolder::Inbox));
                    row.pinned = pinned;
                    row.folder = folder;
                    if !metadata_only {
                        let (messages, has_more) = self.network_newest_history(active_id)?;
                        row.messages = messages;
                        row.has_older_messages = Some(has_more);
                    }
                    views.push(row);
                } else if let Some((draft_item, _)) = active_draft.as_ref() {
                    views.push(draft_only_conversation_view(draft_item));
                }
                let draft = if is_network {
                    self.network_draft_snapshot(active_id)
                } else {
                    active_draft
                        .as_ref()
                        .map(|(draft_item, _)| self.draft_view_if_present(draft_item))
                        .transpose()?
                        .flatten()
                };
                let mut addresses: Vec<(String, Option<String>)> = Vec::new();
                for view in &views {
                    for address in view.participants.iter().flatten().chain([&view.name]) {
                        addresses.push((address.clone(), None));
                    }
                    for message in &view.messages {
                        if let Some(sender) = &message.sender_address {
                            addresses.push((sender.clone(), None));
                        }
                    }
                }
                if let Some((draft_item, _)) = active_draft.as_ref() {
                    let source = draft_item.route.as_ref().map(|route| match route {
                        GatewayRoute::Carrier {
                            gateway_device_id, ..
                        }
                        | GatewayRoute::RcsLink { gateway_device_id } => {
                            gateway_device_id.to_string()
                        }
                    });
                    for recipient in &draft_item.recipients {
                        addresses.push((recipient.clone(), source.clone()));
                    }
                }
                let contacts = crate::contacts::snapshot_contacts_resolution_only(
                    self,
                    &addresses,
                    cached_media_only,
                );
                hydration.deferred_staging |= contacts.deferred_avatar;
                let empty_notifications = peppy_client_core::NotificationSnapshot {
                    notifications: Vec::new(),
                    app_filters: Vec::new(),
                    dismissal_blocks: Vec::new(),
                };
                (
                    views,
                    Some(active_id),
                    true,
                    Some(active_id),
                    requested_redirect,
                    draft,
                    empty_notifications,
                    contacts,
                )
            }
            SnapshotScope::All(_) => {
                let conversations = self
                    .client
                    .list_conversation_projections()
                    .map_err(core_error)?;
                let network = if self.networks_shown() {
                    peppy_desktop_api::networks::network_conversations(&self.client)
                        .map_err(core_error)?
                } else {
                    Vec::new()
                };
                let network_with_ids: Vec<(ConversationId, ConversationView)> = network
                    .into_iter()
                    .filter_map(|view| ConversationId::from_str(&view.id).ok().map(|id| (id, view)))
                    .collect();
                let network_id_list: Vec<ConversationId> =
                    network_with_ids.iter().map(|(id, _)| *id).collect();
                let network_ids: HashSet<ConversationId> =
                    network_id_list.iter().copied().collect();
                let drafts = self.client.compose_drafts().map_err(core_error)?;
                let new_draft_ids = if drafts.is_empty() {
                    HashSet::new()
                } else {
                    self.client.new_compose_draft_ids().map_err(core_error)?
                };
                let drafts_by_conversation: HashMap<ConversationId, _> = drafts
                    .iter()
                    .map(|draft| (draft.conversation_id, draft))
                    .collect();
                let known: HashSet<ConversationId> = conversations
                    .iter()
                    .map(|c| c.summary.conversation_id)
                    .chain(drafts.iter().map(|d| d.conversation_id))
                    .chain(network_ids.iter().copied())
                    .collect();
                let explicitly_requested = requested.is_some();
                let requested_id = requested.and_then(|id| ConversationId::from_str(id).ok());
                let conversation_ids: HashSet<_> = conversations
                    .iter()
                    .map(|c| c.summary.conversation_id)
                    .chain(network_ids.iter().copied())
                    .collect();
                let redirect_target = match requested_id {
                    Some(id) if !conversation_ids.contains(&id) => {
                        self.redirected_conversation(id)?
                    }
                    _ => None,
                };
                let (requested_conversation, redirected, allow_fallback) =
                    resolve_requested_conversation(
                        requested_id,
                        redirect_target,
                        &conversation_ids,
                        &known,
                    );
                let requested_redirect = requested_id.zip(redirected).map(|(from, to)| {
                    peppy_desktop_api::RequestedRedirect {
                        from: from.to_string(),
                        to: to.to_string(),
                    }
                });
                let active = if !allow_fallback {
                    requested_conversation
                } else {
                    requested_conversation
                        .or_else(|| conversations.first().map(|c| c.summary.conversation_id))
                        .or_else(|| network_with_ids.first().map(|(id, _)| *id))
                        .or_else(|| drafts.first().map(|d| d.conversation_id))
                };
                let mut views =
                    Vec::with_capacity(conversations.len() + network_with_ids.len() + drafts.len());
                let mut established: Vec<EstablishedRow<ConversationView>> =
                    Vec::with_capacity(conversations.len() + network_with_ids.len());
                for row in &conversations {
                    let conv_id = row.summary.conversation_id;
                    let draft_entry = drafts_by_conversation
                        .get(&conv_id)
                        .copied()
                        .map(|d| (d, new_draft_ids.contains(&d.draft_id)));
                    let active_history = (!metadata_only && Some(conv_id) == active).then(|| {
                        (requested_conversation.is_some() && Some(conv_id) == active)
                            .then_some(history_from_message_id)
                            .flatten()
                    });
                    let tie_index = established.len();
                    established.push(self.build_carrier_row(
                        row,
                        draft_entry,
                        active_history,
                        bounded_history,
                        &reaction_gateways,
                        (&mut budget, &mut hydration),
                        tie_index,
                    )?);
                }
                let network_pins = if network_id_list.is_empty() {
                    HashMap::new()
                } else {
                    self.pin_states(&network_id_list)?
                };
                for (conv_id, mut row) in network_with_ids {
                    let (pinned, folder) = network_pins
                        .get(&conv_id)
                        .copied()
                        .unwrap_or((false, ConversationFolder::Inbox));
                    row.pinned = pinned;
                    row.folder = folder;
                    if !metadata_only && Some(conv_id) == active {
                        let (messages, has_more) = self.network_newest_history(conv_id)?;
                        row.messages = messages;
                        row.has_older_messages = Some(has_more);
                    }
                    established.push(EstablishedRow {
                        pinned,
                        own_key: 0,
                        id: conv_id,
                        tie: (1, 0, conv_id.to_string()),
                        view: row,
                    });
                }
                let activity = if network_id_list.is_empty() {
                    HashMap::new()
                } else {
                    self.activity_keys(&network_id_list)?
                };
                views.extend(order_established(established, &activity));
                for draft in drafts
                    .iter()
                    .filter(|d| !conversation_ids.contains(&d.conversation_id))
                {
                    views.push(draft_only_conversation_view(draft));
                }
                let draft = match active {
                    Some(id) if network_ids.contains(&id) => self.network_draft_snapshot(id),
                    _ => active
                        .and_then(|id| drafts_by_conversation.get(&id).copied())
                        .map(|draft| self.draft_view_if_present(draft))
                        .transpose()?
                        .flatten(),
                };
                let notification_snapshot =
                    self.client.notification_snapshot().map_err(core_error)?;
                let mut addresses: Vec<(String, Option<String>)> = Vec::new();
                for view in &views {
                    for address in view.participants.iter().flatten().chain([&view.name]) {
                        addresses.push((address.clone(), None));
                    }
                }
                for draft in &drafts {
                    let source = draft.route.as_ref().map(|route| match route {
                        GatewayRoute::Carrier {
                            gateway_device_id, ..
                        }
                        | GatewayRoute::RcsLink { gateway_device_id } => {
                            gateway_device_id.to_string()
                        }
                    });
                    for recipient in &draft.recipients {
                        addresses.push((recipient.clone(), source.clone()));
                    }
                }
                for notification in &notification_snapshot.notifications {
                    addresses.push((
                        notification.title.clone(),
                        Some(notification.target.source_device_id.clone()),
                    ));
                }
                let contacts = crate::contacts::snapshot_contacts(self, &addresses);
                (
                    views,
                    active,
                    explicitly_requested,
                    requested_conversation,
                    requested_redirect,
                    draft,
                    notification_snapshot,
                    contacts,
                )
            }
        };
        let pending = self.client.pending_outbox_count().map_err(core_error)? as u64;
        let quarantine = self.client.quarantine_count().map_err(core_error)? as u64;
        let keys = self.client.key_status().map_err(core_error)?;
        let status = self
            .status
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let (encryption_state, unlocked) = encryption_state(
            self.mismatch.load(Ordering::Relaxed),
            status.vault.as_ref(),
            &keys,
        );
        let displayed_unlocked = matches!(encryption_state, EncryptionState::Unlocked { .. });
        let encryption = match encryption_state {
            EncryptionState::Mismatch => dto::Encryption {
                state: "mismatch",
                profile_fingerprint: None,
            },
            EncryptionState::Unlocked {
                profile_fingerprint,
            } => dto::Encryption {
                state: "unlocked",
                profile_fingerprint,
            },
            EncryptionState::Locked => dto::Encryption {
                state: "locked",
                profile_fingerprint: None,
            },
        };
        let tone_overrides = unlocked
            .then(|| self.client.conversation_tones().map_err(core_error))
            .transpose()?;
        // A refused import keeps the connection live; the code tells the UI why history is missing.
        let too_large = self
            .snapshot_too_large
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .is_marked();
        let connection = if status.revoked {
            dto::Connection {
                state: "error",
                origin,
                error_code: Some("revoked"),
            }
        } else if status.live {
            dto::Connection {
                state: "connected",
                origin,
                error_code: if too_large {
                    Some("snapshot-too-large")
                } else {
                    status.work_error
                },
            }
        } else {
            dto::Connection {
                state: "offline",
                origin,
                error_code: status.error_code.or(Some("connecting")),
            }
        };
        drop(status);
        let rcs_status = {
            let status = self
                .status
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            dto::rcs_status::snapshot_at(
                &self.client,
                &status.gateways,
                &status.revoked_device_ids,
                dto::rcs_status::SnapshotAccess {
                    active_conversation: active,
                    active_is_existing: active.is_some_and(|id| {
                        views
                            .iter()
                            .any(|item| item.id == id.to_string() && !item.draft_only)
                    }) && (!explicitly_requested
                        || requested_conversation.is_some()),
                    roster_validated: status.rcs_roster_validated,
                    unlocked: displayed_unlocked,
                    now_ms: now_ms(),
                },
            )
            .map_err(core_error)?
        };
        let sync_progress = self.sync_progress()?;
        let status = self
            .status
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let snapshot = Snapshot {
            version: "1",
            mode: "native",
            writes_paused: matches!(sync_progress.phase, dto::SyncProgressPhase::Updating),
            session_scope_id: Some(self.attachment_retention_session_scope_id()),
            connection,
            encryption,
            gateways: status.gateways.clone(),
            conversations: views,
            notifications: notification_snapshot.notifications,
            app_filters: notification_snapshot.app_filters,
            notification_dismissal_blocks: notification_snapshot
                .dismissal_blocks
                .into_iter()
                .map(dto::NotificationDismissalBlock::from)
                .collect(),
            notification_preferences,
            active_conversation_id: active.map(|id| id.to_string()),
            requested_redirect,
            draft,
            head,
            desktop: None,
            device_role: status.device_role.clone(),
            pending_count: pending,
            quarantine_count: quarantine,
            contact_resolution: contacts.resolution,
            contact_name_conflicts: contacts.name_conflicts,
            contact_books: contacts.books,
            contacts_pending_count: contacts.pending_count,
            contact_sync: contacts.sync,
            tone_overrides,
            sync_progress: Some(sync_progress),
            rcs_status,
        };
        hydration.deferred_staging |= cached_media_only && hydration.eligible_remain;
        Ok((snapshot, hydration))
    }

    pub(crate) fn snapshot_conversation_only(
        &self,
        requested: &str,
        history_from_message_id: Option<&str>,
        head: Head,
        origin: Option<String>,
        notification_preferences: NotificationPreferences,
        metadata_only: bool,
    ) -> BridgeResult<(Snapshot, DeferredHydration)> {
        self.snapshot_projected(
            history_from_message_id,
            head,
            origin,
            notification_preferences,
            SnapshotScope::Conversation {
                requested,
                allow_redirect: true,
            },
            ProjectionMode {
                metadata_only,
                bounded_history: true,
                cached_media_only: false,
            },
        )
    }

    pub fn snapshot_scoped(
        &self,
        requested: &str,
        history_from_message_id: Option<&str>,
        head: Head,
        origin: Option<String>,
        notification_preferences: NotificationPreferences,
    ) -> BridgeResult<(Snapshot, DeferredHydration)> {
        self.snapshot_projected(
            history_from_message_id,
            head,
            origin,
            notification_preferences,
            SnapshotScope::Conversation {
                requested,
                allow_redirect: false,
            },
            ProjectionMode {
                metadata_only: false,
                bounded_history: false,
                cached_media_only: false,
            },
        )
    }

    pub(crate) fn snapshot_scoped_for_staging(
        &self,
        requested: &str,
        head: Head,
        origin: Option<String>,
        notification_preferences: NotificationPreferences,
    ) -> BridgeResult<(Snapshot, DeferredHydration)> {
        self.snapshot_projected(
            None,
            head,
            origin,
            notification_preferences,
            SnapshotScope::Conversation {
                requested,
                allow_redirect: false,
            },
            ProjectionMode {
                metadata_only: false,
                bounded_history: false,
                cached_media_only: true,
            },
        )
    }

    pub fn snapshot_scoped_metadata_only(
        &self,
        requested: &str,
        head: Head,
        origin: Option<String>,
        notification_preferences: NotificationPreferences,
    ) -> BridgeResult<(Snapshot, DeferredHydration)> {
        self.snapshot_projected(
            None,
            head,
            origin,
            notification_preferences,
            SnapshotScope::Conversation {
                requested,
                allow_redirect: false,
            },
            ProjectionMode {
                metadata_only: true,
                bounded_history: false,
                cached_media_only: false,
            },
        )
    }

    /// Persists the last reported gateway views (non-secret display/routing data, mode 0600).
    pub fn persist_gateways(&self, views: &[GatewayView]) {
        if let Ok(bytes) = serde_json::to_vec(views) {
            let _ = crate::fsutil::write_private_atomic(&self.data_dir.join(GATEWAYS_FILE), &bytes);
        }
    }

    pub(crate) fn persist_revoked_devices(&self, ids: &HashSet<String>) {
        if ids.len() > MAX_REVOKED_DEVICES {
            eprintln!("peppy: too many revoked devices to persist");
            return;
        }
        if let Ok(bytes) = serde_json::to_vec(ids) {
            let _ = crate::fsutil::write_private_atomic(
                &self.data_dir.join(REVOKED_DEVICES_FILE),
                &bytes,
            );
        }
    }

    pub fn set_status(&self, update: impl FnOnce(&mut NetStatus)) {
        update(
            &mut self
                .status
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()),
        );
    }

    #[cfg(test)]
    pub(crate) fn set_security_status(&self, update: impl FnOnce(&mut NetStatus)) {
        {
            let _gate = self
                .read_authority_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            self.set_status(update);
        }
        self.live_context_wake.notify_one();
    }

    /// Publishes only a non-regressing authenticated server vault observation.
    pub(crate) fn publish_vault_summary(&self, candidate: VaultSummary) {
        let mut updated = false;
        {
            let _gate = self
                .read_authority_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            self.set_status(|status| {
                if status
                    .vault
                    .as_ref()
                    .is_none_or(|current| candidate.epoch > current.epoch || candidate == *current)
                {
                    updated = status.vault.as_ref() != Some(&candidate);
                    status.vault = Some(candidate);
                }
            });
        }
        if updated {
            self.invalidate_staged_snapshots();
        }
        self.live_context_wake.notify_one();
    }

    /// A verified older profile must not clear a mismatch from a newer observation.
    pub(crate) fn clear_mismatch_after_verified_unlock(&self, verified: &VaultSummary) {
        let changed = {
            let _gate = self
                .read_authority_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let current = self.status.lock().unwrap_or_else(|p| p.into_inner());
            let mut observed = self
                .unlock_observation
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let current_allows = current
                .vault
                .as_ref()
                .is_none_or(|vault| vault.epoch < verified.epoch || vault == verified)
                && observed
                    .as_ref()
                    .is_none_or(|prior| prior.epoch < verified.epoch || prior == verified);
            if current_allows {
                *observed = Some(verified.clone());
                self.mismatch.swap(false, Ordering::AcqRel)
            } else {
                false
            }
        };
        if changed {
            self.invalidate_staged_snapshots();
            self.live_context_wake.notify_one();
        }
    }
}

/// The newest page of a network conversation, oldest first, and whether older messages exist.
impl Session {
    /// The store's activity key for each conversation, batched under the client's cap.
    fn activity_keys(&self, ids: &[ConversationId]) -> BridgeResult<HashMap<ConversationId, i64>> {
        let mut keys = HashMap::new();
        for chunk in ids.chunks(CLIENT_BATCH) {
            keys.extend(
                self.client
                    .conversation_activity_ms(chunk)
                    .map_err(core_error)?,
            );
        }
        Ok(keys)
    }

    /// The pin and folder of each conversation, batched under the client's cap.
    fn pin_states(
        &self,
        ids: &[ConversationId],
    ) -> BridgeResult<HashMap<ConversationId, (bool, ConversationFolder)>> {
        let mut states = HashMap::new();
        for chunk in ids.chunks(CLIENT_BATCH) {
            for (id, pinned, folder) in self
                .client
                .conversation_pin_states(chunk)
                .map_err(core_error)?
            {
                states.insert(id, (pinned, folder));
            }
        }
        Ok(states)
    }

    fn network_newest_history(
        &self,
        conversation: ConversationId,
    ) -> BridgeResult<(Vec<dto::MessageView>, bool)> {
        let mut rows = peppy_desktop_api::networks::network_message_page(
            &self.client,
            &conversation.to_string(),
            None,
            u32::try_from(INITIAL_HISTORY_MESSAGES + 1).unwrap_or(u32::MAX),
        )
        .map_err(core_error)?;
        let has_more = rows.len() > INITIAL_HISTORY_MESSAGES;
        rows.truncate(INITIAL_HISTORY_MESSAGES);
        rows.reverse();
        Ok((rows, has_more))
    }
}

const NETWORK_MEDIA_SCAN_PAGE: u32 = 100;
/// Bounds the messages one Media page scans when most of them carry no attachments.
const NETWORK_MEDIA_MAX_SCAN_PAGES: usize = 10;

/// The Media tab items of one network message: its attachments that carry a media id. An attachment
/// without one cannot be opened, so it is not listed.
fn network_media_items(
    row: &peppy_client_core::networks::store::NetworkMessageView,
) -> Vec<peppy_desktop_api::MediaPageItemView> {
    peppy_desktop_api::networks::network_message_view(row)
        .attachments
        .into_iter()
        .enumerate()
        .filter(|(_, attachment)| AttachmentId::from_str(&attachment.id).is_ok())
        .map(
            |(position, attachment)| peppy_desktop_api::MediaPageItemView {
                message_id: row.message_id.to_string(),
                sender_address: (row.direction == NetworkDirection::Incoming)
                    .then(|| row.sender_ref.clone()),
                timestamp: row.sent_at_ms.to_string(),
                attachment,
                media_meta: None,
                cursor: network_media_cursor(row, position),
            },
        )
        .collect()
}

fn network_media_cursor(
    row: &peppy_client_core::networks::store::NetworkMessageView,
    position: usize,
) -> peppy_desktop_api::MediaCursorView {
    peppy_desktop_api::MediaCursorView {
        sort_at_ms: row.sent_at_ms.to_string(),
        local_order: row.local_order.to_string(),
        message_id: row.message_id.to_string(),
        attachment_position: u32::try_from(position).unwrap_or(u32::MAX),
    }
}

/// The read-watermark order of a network message: its send time, then its message id. Client-core
/// moves a watermark only forward in this order, so the mark targets the greatest pair.
fn watermark_key(sent_at_ms: i64, message_id: &MessageId) -> (i64, String) {
    (sent_at_ms, message_id.to_string())
}

fn window_context_refused() -> BridgeError {
    BridgeError::new(
        "window-context",
        "A composer window can only mark its own conversation messages as seen.",
    )
}

fn batch_refused() -> BridgeError {
    BridgeError::new(
        "invalid-message",
        "Mark-seen batches must belong to one network conversation.",
    )
}

fn session_changed() -> BridgeError {
    BridgeError::new(
        "session-changed",
        "The session changed before the draft was saved.",
    )
}

fn network_attachment_refused() -> BridgeError {
    BridgeError::new(
        "invalid-request",
        "Attachments can't be sent in a network conversation yet.",
    )
}

fn network_draft_view(conversation: ConversationId, draft: &NetworkDraft) -> DraftView {
    DraftView {
        id: draft.id.clone(),
        conversation_id: conversation.to_string(),
        text: draft.text.clone(),
        recipient_ids: Vec::new(),
        attachment_ids: Vec::new(),
        attachments: None,
        gateway_id: None,
        sim_id: None,
        revision: draft.revision.to_string(),
        group_name: None,
        sync: None,
    }
}

fn window_conversation(request: &MessageWindowRequest) -> &str {
    match request {
        MessageWindowRequest::Around {
            conversation_id, ..
        }
        | MessageWindowRequest::Older {
            conversation_id, ..
        }
        | MessageWindowRequest::Newer {
            conversation_id, ..
        }
        | MessageWindowRequest::Refresh {
            conversation_id, ..
        } => conversation_id,
    }
}

/// The client's batch cap for conversation-id reads.
const CLIENT_BATCH: usize = 500;

/// One conversation row of the merged list, with the key its own list used as a fallback.
struct EstablishedRow<T> {
    pinned: bool,
    own_key: i64,
    id: ConversationId,
    /// Ties on activity: carrier rows keep their list order `(0, index, "")`; network rows sort by
    /// conversation id `(1, 0, id)`. Carrier rows come before network rows.
    tie: (u8, usize, String),
    view: T,
}

/// A row with its order key: pinned, activity, tie-break, and the row's view.
type Keyed<T> = (bool, i64, (u8, usize, String), T);

/// Orders carrier and network rows like the carrier list: pinned first, then newest activity. The
/// activity key is the batched store key (carrier `MAX(sort_at_ms)`, network `MAX(sent_at_ms)`); a
/// row the batch did not return keeps its own key. Ties break on the conversation id.
fn order_established<T>(
    rows: Vec<EstablishedRow<T>>,
    activity: &HashMap<ConversationId, i64>,
) -> Vec<T> {
    let mut keyed: Vec<Keyed<T>> = rows
        .into_iter()
        .map(|row| {
            let key = activity.get(&row.id).copied().unwrap_or(row.own_key);
            (row.pinned, key, row.tie, row.view)
        })
        .collect();
    keyed.sort_by_key(|(pinned, key, tie, _)| {
        (
            std::cmp::Reverse(*pinned),
            std::cmp::Reverse(*key),
            tie.clone(),
        )
    });
    keyed.into_iter().map(|(_, _, _, view)| view).collect()
}

pub(crate) fn latest_counterpart(latest: &peppy_client_core::LatestMessageSummary) -> String {
    match latest.direction {
        peppy_client_core::Direction::Incoming => latest
            .sender_address
            .clone()
            .unwrap_or_else(|| "Unknown sender".into()),
        peppy_client_core::Direction::Outgoing if latest.recipients.is_empty() => {
            "Unknown recipient".into()
        }
        peppy_client_core::Direction::Outgoing => latest.recipients.join(", "),
    }
}

fn draft_only_conversation_view(draft: &peppy_client_core::ComposeDraft) -> ConversationView {
    ConversationView {
        source: None,
        id: draft.conversation_id.to_string(),
        name: if draft.recipients.is_empty() {
            "New message".into()
        } else {
            draft.recipients.join(", ")
        },
        preview: if draft.text.is_empty() {
            "Draft".into()
        } else {
            format!("Draft: {}", draft.text.chars().take(80).collect::<String>())
        },
        unread: 0,
        messages: Vec::new(),
        has_older_messages: None,
        participants: None,
        recipientless_draft: draft.recipients.is_empty(),
        draft_only: true,
        compose_intent: true,
        pinned: false,
        folder: ConversationFolder::Inbox,
        folder_reason: None,
        unblock: None,
        can_unblock: false,
        rcs_encryption: None,
        rcs_history_gap: false,
        group: None,
        reaction_support: None,
        reaction_gateway_id: None,
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(i64::MAX)
}

fn snapshot_preview_ids(messages: &[Message]) -> HashSet<AttachmentId> {
    bounded_preview_ids(
        messages
            .iter()
            .rev()
            .take(INITIAL_HISTORY_MESSAGES)
            .flat_map(|message| {
                message
                    .payload
                    .record
                    .attachments
                    .iter()
                    .map(|attachment| attachment.attachment_id)
            }),
    )
}

fn bounded_preview_ids(ids: impl IntoIterator<Item = AttachmentId>) -> HashSet<AttachmentId> {
    let mut eligible = HashSet::with_capacity(MAX_ELIGIBLE_PREVIEWS_PER_SNAPSHOT);
    for id in ids {
        eligible.insert(id);
        if eligible.len() == MAX_ELIGIBLE_PREVIEWS_PER_SNAPSHOT {
            break;
        }
    }
    eligible
}

#[cfg(test)]
mod tests {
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
            resolve_requested_conversation(
                Some(ConversationId::new()),
                None,
                &conversations,
                &known
            ),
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
}

#[cfg(test)]
mod activity_order_tests {
    use super::*;

    #[test]
    fn a_legacy_carrier_row_sorts_by_its_stored_key_not_zero() {
        let legacy = ConversationId::new();
        let other = ConversationId::new();
        // The legacy row has no payload timestamps (its own key is 0); the batched activity key is
        // its stored insertion time, so it sorts above the row whose own key is 100.
        let activity = HashMap::from([(legacy, 500_i64)]);
        let ordered = order_established(
            vec![
                EstablishedRow {
                    pinned: false,
                    own_key: 0,
                    id: legacy,
                    tie: (0, 0, String::new()),
                    view: "legacy",
                },
                EstablishedRow {
                    pinned: false,
                    own_key: 100,
                    id: other,
                    tie: (0, 0, String::new()),
                    view: "other",
                },
            ],
            &activity,
        );
        assert_eq!(ordered, vec!["legacy", "other"]);
    }

    #[test]
    fn pinned_rows_lead_then_activity_then_the_carrier_list_order() {
        let (a, b, pinned) = (
            ConversationId::new(),
            ConversationId::new(),
            ConversationId::new(),
        );
        let activity = HashMap::from([(a, 10_i64), (b, 10_i64), (pinned, 1_i64)]);
        let ordered = order_established(
            vec![
                EstablishedRow {
                    pinned: false,
                    own_key: 0,
                    id: a,
                    tie: (0, 0, String::new()),
                    view: "a",
                },
                EstablishedRow {
                    pinned: true,
                    own_key: 0,
                    id: pinned,
                    tie: (0, 0, String::new()),
                    view: "pinned",
                },
                EstablishedRow {
                    pinned: false,
                    own_key: 0,
                    id: b,
                    tie: (0, 1, String::new()),
                    view: "b",
                },
            ],
            &activity,
        );
        assert_eq!(ordered[0], "pinned");
        // Equal activity: the carrier list order decides (`a` was listed before `b`).
        assert_eq!(ordered[1..], ["a", "b"]);
    }

    #[test]
    fn equal_time_carrier_rows_keep_the_list_order_and_network_ties_sort_by_id() {
        let (first, second) = (ConversationId::new(), ConversationId::new());
        let (larger, smaller) = if first > second {
            (first, second)
        } else {
            (second, first)
        };
        // The carrier list listed `larger` first; its UUID is the greater one, so a UUID tie-break
        // would put it second. The list order must win.
        let activity = HashMap::from([(larger, 7_i64), (smaller, 7_i64)]);
        let carriers = order_established(
            vec![
                EstablishedRow {
                    pinned: false,
                    own_key: 0,
                    id: larger,
                    tie: (0, 0, String::new()),
                    view: "carrier-listed-first",
                },
                EstablishedRow {
                    pinned: false,
                    own_key: 0,
                    id: smaller,
                    tie: (0, 1, String::new()),
                    view: "carrier-listed-second",
                },
            ],
            &activity,
        );
        assert_eq!(
            carriers,
            vec!["carrier-listed-first", "carrier-listed-second"]
        );

        let networks = order_established(
            vec![
                EstablishedRow {
                    pinned: false,
                    own_key: 0,
                    id: larger,
                    tie: (1, 0, larger.to_string()),
                    view: "network-larger-id",
                },
                EstablishedRow {
                    pinned: false,
                    own_key: 0,
                    id: smaller,
                    tie: (1, 0, smaller.to_string()),
                    view: "network-smaller-id",
                },
            ],
            &activity,
        );
        assert_eq!(networks, vec!["network-smaller-id", "network-larger-id"]);
    }

    #[test]
    fn bounded_cache_evicts_oldest_inserted_entry_and_avatar_capacity_is_2048() {
        assert_eq!(MAX_AVATAR_CACHE, 2048);
        let mut cache = BoundedCache::new(3);
        let a = AttachmentId::new();
        let b = AttachmentId::new();
        let c = AttachmentId::new();
        let d = AttachmentId::new();

        cache.insert(a, Some("a".into()));
        cache.insert(b, Some("b".into()));
        cache.insert(c, Some("c".into()));

        // Reading `a` does not protect it: it is still the oldest inserted entry.
        assert_eq!(cache.get(&a), Some(Some("a".into())));
        cache.insert(d, Some("d".into()));

        assert_eq!(cache.get(&a), None);
        assert_eq!(cache.get(&b), Some(Some("b".into())));
        assert_eq!(cache.get(&c), Some(Some("c".into())));
        assert_eq!(cache.get(&d), Some(Some("d".into())));
    }

    #[test]
    fn bounded_cache_reinsert_replaces_value_without_moving_entry() {
        let mut cache = BoundedCache::new(2);
        let a = AttachmentId::new();
        let b = AttachmentId::new();
        let c = AttachmentId::new();

        cache.insert(a, Some("a".into()));
        cache.insert(b, Some("b".into()));
        cache.insert(a, Some("a-replaced".into()));
        assert_eq!(cache.get(&a), Some(Some("a-replaced".into())));
        cache.insert(c, Some("c".into()));

        assert_eq!(cache.get(&a), None);
        assert_eq!(cache.get(&b), Some(Some("b".into())));
        assert_eq!(cache.get(&c), Some(Some("c".into())));
    }
}
