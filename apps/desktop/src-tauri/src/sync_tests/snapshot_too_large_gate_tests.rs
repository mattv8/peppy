use super::*;
use crate::tests::{fixture_at, open};

const SIX_HOURS: Duration = Duration::from_secs(6 * 60 * 60);

#[test]
fn first_attempt_at_start_is_not_blocked() {
    let gate = SnapshotTooLargeGate::default();
    assert_eq!(gate.wait_before_attempt(Instant::now()), Duration::ZERO);
}

#[test]
fn too_large_begin_waits_six_hours_without_an_immediate_retry() {
    let start = Instant::now();
    let mut gate = SnapshotTooLargeGate::default();
    gate.record_too_large(start);
    assert_eq!(gate.wait_before_attempt(start), SIX_HOURS);
    assert_eq!(
        gate.wait_before_attempt(start + Duration::from_secs(60 * 60)),
        SIX_HOURS - Duration::from_secs(60 * 60)
    );
    assert_eq!(
        gate.wait_before_attempt(start + SIX_HOURS - Duration::from_millis(1)),
        Duration::from_millis(1)
    );
}

#[test]
fn retry_is_allowed_once_six_hours_have_passed() {
    let start = Instant::now();
    let mut gate = SnapshotTooLargeGate::default();
    gate.record_too_large(start);
    assert_eq!(gate.wait_before_attempt(start + SIX_HOURS), Duration::ZERO);
    assert_eq!(
        gate.wait_before_attempt(start + SIX_HOURS + Duration::from_secs(1)),
        Duration::ZERO
    );
}

#[test]
fn completed_round_clears_the_block() {
    let start = Instant::now();
    let mut gate = SnapshotTooLargeGate::default();
    gate.record_too_large(start);
    gate.clear();
    assert_eq!(gate, SnapshotTooLargeGate::default());
    assert_eq!(gate.wait_before_attempt(start), Duration::ZERO);
}

#[test]
fn a_new_too_large_begin_after_clear_starts_a_fresh_window() {
    let start = Instant::now();
    let mut gate = SnapshotTooLargeGate::default();
    gate.record_too_large(start);
    gate.clear();
    let later = start + Duration::from_secs(60 * 60);
    gate.record_too_large(later);
    assert_eq!(gate.wait_before_attempt(later), SIX_HOURS);
    // The fresh window runs from `later`, so the original six hours have no effect.
    assert_eq!(
        gate.wait_before_attempt(start + SIX_HOURS),
        Duration::from_secs(60 * 60)
    );
    assert_eq!(gate.wait_before_attempt(later + SIX_HOURS), Duration::ZERO);
}

#[test]
fn a_refused_retry_restarts_the_window_from_the_refusal() {
    let start = Instant::now();
    let mut gate = SnapshotTooLargeGate::default();
    gate.record_too_large(start);
    let retry = start + SIX_HOURS;
    assert_eq!(gate.wait_before_attempt(retry), Duration::ZERO);
    gate.record_too_large(retry);
    assert_eq!(gate.wait_before_attempt(retry), SIX_HOURS);
    assert!(gate.is_marked());
}

#[test]
fn refusal_stays_reported_until_a_begin_succeeds() {
    let start = Instant::now();
    let mut gate = SnapshotTooLargeGate::default();
    gate.record_too_large(start);
    assert!(gate.is_marked());
    assert!(gate.wait_before_attempt(start + SIX_HOURS).is_zero());
    assert!(
        gate.is_marked(),
        "an expired window alone must not clear the report"
    );
}

fn too_large_session() -> Arc<Session> {
    let f = fixture_at("http://127.0.0.1:1");
    Arc::new(open(&f, &f.binding, &[]))
}

/// An unlocked session, for calls that need the core database (contact-repair latch). The fixture
/// owns the database directory, so the caller keeps it alive for the whole test.
fn unlocked_too_large_session() -> (crate::tests::Fixture, Arc<Session>) {
    let f = fixture_at("http://127.0.0.1:1");
    let session = Arc::new(open(&f, &f.binding, &[]));
    session
        .client
        .unlock(&f.profile, &f.header, crate::tests::PHRASE)
        .unwrap();
    (f, session)
}

#[test]
fn connection_view_reports_a_refused_import_as_connected_with_its_code() {
    let session = too_large_session();
    session.set_status(|status| status.live = true);
    let before = session
        .snapshot(None, None, crate::head(), None, Default::default())
        .unwrap()
        .0;
    assert_eq!(before.connection.state, "connected");
    assert_eq!(before.connection.error_code, None);

    snapshot_gate(&session).record_too_large(Instant::now());
    let during = session
        .snapshot(None, None, crate::head(), None, Default::default())
        .unwrap()
        .0;
    assert_eq!(during.connection.state, "connected");
    assert_eq!(during.connection.error_code, Some("snapshot-too-large"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_window_defers_the_optional_repair_without_failing_the_live_round() {
    let (_fixture, session) = unlocked_too_large_session();
    session.client.request_contact_repair().unwrap();
    snapshot_gate(&session).record_too_large(Instant::now());
    // The repair is only deferred: the round that calls it must not fail, so replay, drafts and
    // outbox keep running, and the live task does not sleep out the window.
    repair_if_required(&session).await.unwrap();
    assert!(!session
        .repair_attempted
        .load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_window_stops_snapshot_resync_before_any_network_or_core_work() {
    let session = too_large_session();
    snapshot_gate(&session).record_too_large(Instant::now());
    let error = snapshot_resync(&session).await.unwrap_err();
    assert_eq!(error.code, SNAPSHOT_TOO_LARGE_CODE);
}

#[test]
fn refused_contact_repair_is_released_so_it_can_run_after_the_window() {
    let session = too_large_session();
    session
        .repair_attempted
        .store(true, std::sync::atomic::Ordering::SeqCst);
    settle_repair_attempt(
        &session,
        &Err(BridgeError::new(SNAPSHOT_TOO_LARGE_CODE, "too large")),
    );
    assert!(!session
        .repair_attempted
        .load(std::sync::atomic::Ordering::SeqCst));

    session
        .repair_attempted
        .store(true, std::sync::atomic::Ordering::SeqCst);
    settle_repair_attempt(&session, &Ok(()));
    assert!(session
        .repair_attempted
        .load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn failed_repair_attempt_is_spent_until_rearmed() {
    let session = too_large_session();
    session
        .repair_attempted
        .store(true, std::sync::atomic::Ordering::SeqCst);
    settle_repair_attempt(&session, &Err(BridgeError::new("offline", "offline")));
    assert!(session.repair_exhausted());
    session
        .repair_attempted
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(!session.repair_exhausted());
}

#[test]
fn refused_repair_remains_retryable() {
    let session = too_large_session();
    session
        .repair_attempted
        .store(true, std::sync::atomic::Ordering::SeqCst);
    settle_repair_attempt(
        &session,
        &Err(BridgeError::new(SNAPSHOT_TOO_LARGE_CODE, "too large")),
    );
    assert!(!session.repair_exhausted());
    assert!(!session
        .repair_attempted
        .load(std::sync::atomic::Ordering::SeqCst));
    session
        .repair_attempted
        .store(true, std::sync::atomic::Ordering::SeqCst);
    settle_repair_attempt(
        &session,
        &Err(core_error(peppy_client_core::Error::RecoveryPending)),
    );
    assert!(!session.repair_exhausted());
    assert!(!session
        .repair_attempted
        .load(std::sync::atomic::Ordering::SeqCst));
}
