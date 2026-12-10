use super::*;
use crate::tests::{fixture_at, open};

#[tokio::test]
async fn timeout_does_not_abort_a_worker() {
    let (release, released) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(async move {
        released.await.unwrap();
    });
    let mut workers = vec![worker];
    assert!(!join_workers(&mut workers, Duration::from_millis(1)).await);
    assert!(!workers[0].is_finished());
    release.send(()).unwrap();
    assert!(join_workers(&mut workers, Duration::from_secs(1)).await);
}

#[tokio::test]
async fn cancelling_a_session_waits_for_admitted_blocking_core_work_to_drain() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::sync_channel(1);
    session.track_worker(tokio::spawn(async move {
        let _ = blocking(move || {
            entered.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok::<(), BridgeError>(())
        })
        .await;
    }));

    entered_rx.await.unwrap();
    assert!(!drain(&session, Duration::from_millis(1)).await);
    release.send(()).unwrap();
    assert!(drain(&session, Duration::from_secs(1)).await);
}

#[tokio::test]
async fn drain_all_retains_timed_out_retired_session_workers() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    Session::register_started(&session);
    let worker_session = session.clone();
    let (release, released) = tokio::sync::oneshot::channel();
    session.track_worker(tokio::spawn(async move {
        let _session = worker_session;
        released.await.unwrap();
    }));
    drop(session);

    assert!(!drain_all(Duration::from_millis(1)).await);
    release.send(()).unwrap();
    assert!(drain_all(Duration::from_secs(1)).await);
}

#[test]
fn gateway_refresh_keeps_only_authenticated_non_revoked_roster_members() {
    let fixture = fixture_at("http://127.0.0.1:9");
    let session = open(&fixture, &fixture.binding, &[]);
    let active_peer = uuid::Uuid::new_v4().to_string();
    let revoked_peer = uuid::Uuid::new_v4().to_string();
    let devices: DevicesResponse = serde_json::from_value(serde_json::json!({"devices": [
        {"device_id": fixture.binding.device_id, "role": "device", "revoked": false},
        {"device_id": active_peer, "role": "gateway", "revoked": false},
        {"device_id": revoked_peer, "role": "device", "revoked": true}
    ]}))
    .unwrap();
    let capabilities: CapabilitiesResponse =
        serde_json::from_value(serde_json::json!({"capabilities": []})).unwrap();

    apply_gateway_refresh(&session, &devices, &capabilities);

    let status = session.status.lock().unwrap();
    assert!(status.rcs_roster_validated);
    assert_eq!(
        status.rcs_live_roster,
        vec![fixture.binding.device_id, active_peer]
    );
}
