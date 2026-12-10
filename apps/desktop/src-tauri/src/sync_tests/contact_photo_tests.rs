use super::*;
use crate::contacts::tests::mock_server;
use crate::tests::{fixture_at, open};
use serde_json::{json, Value};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reclaim_fetches_proof_inputs_before_deleting() {
    let (origin, seen) = mock_server(|method, path, _| match (method, path) {
            ("GET", "/v1/snapshot") => (200, json!({"high_water_cursor": "80", "record_count": "0", "compaction_supported": true, "compaction_generation": "3"}).to_string()),
            ("GET", "/v1/events?after=0&limit=1") => (200, json!({"high_water_cursor": "80", "replay_floor_cursor": "50", "next_after": null, "events": []}).to_string()),
            ("DELETE", _) => (409, json!({"code": "attachment_release_not_proven"}).to_string()),
            _ => (404, "{}".into()),
        }).await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let remote = uuid::Uuid::new_v4().to_string();
    let reclaims = vec![PhotoReclaim {
        attachment_id: uuid::Uuid::new_v4().to_string(),
        remote_object_id: remote.clone(),
        release_after_cursor: Some("40".into()),
    }];

    reclaim_contact_photos(&session, &reclaims).await.unwrap();

    // Pins current behaviour of review finding D-31; flip this assertion when the fix is authorized.
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .map(|request| (request.method.clone(), request.path.clone()))
            .collect::<Vec<_>>(),
        vec![
            ("GET".into(), "/v1/snapshot".into()),
            ("GET".into(), "/v1/events?after=0&limit=1".into()),
            ("DELETE".into(), format!("/v1/attachments/{remote}")),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reclaims_use_fresh_generation_and_floor_only_once_the_floor_covers_references() {
    let (origin, seen) = mock_server(|method, path, _| match (method, path) {
            ("GET", "/v1/snapshot") => (200, json!({"high_water_cursor": "80", "record_count": "0", "compaction_supported": true, "compaction_generation": "3"}).to_string()),
            ("GET", p) if p.starts_with("/v1/events") => (200, json!({"high_water_cursor": "80", "replay_floor_cursor": "50", "next_after": null, "events": []}).to_string()),
            ("DELETE", _) => (409, json!({"code": "attachment_release_not_proven"}).to_string()),
            _ => (404, "{}".into()),
        })
        .await;
    let f = fixture_at(&origin);
    let session = Arc::new(open(&f, &f.binding, &[]));
    let covered = uuid::Uuid::new_v4().to_string();
    let uncovered = uuid::Uuid::new_v4().to_string();
    let reclaims = vec![
        PhotoReclaim {
            attachment_id: uuid::Uuid::new_v4().to_string(),
            remote_object_id: covered.clone(),
            release_after_cursor: Some("40".into()),
        },
        PhotoReclaim {
            attachment_id: uuid::Uuid::new_v4().to_string(),
            remote_object_id: uncovered.clone(),
            release_after_cursor: Some("60".into()),
        },
        PhotoReclaim {
            attachment_id: uuid::Uuid::new_v4().to_string(),
            remote_object_id: uuid::Uuid::new_v4().to_string(),
            release_after_cursor: None,
        },
    ];
    reclaim_contact_photos(&session, &reclaims).await.unwrap();
    let seen = seen.lock().unwrap().clone();
    let deletes = seen
        .iter()
        .filter(|s| s.method == "DELETE")
        .collect::<Vec<_>>();
    assert_eq!(
        deletes.len(),
        1,
        "only the candidate whose references the floor covers"
    );
    assert_eq!(deletes[0].path, format!("/v1/attachments/{covered}"));
    let body: Value = serde_json::from_str(&deletes[0].body).unwrap();
    assert_eq!(
        body,
        json!({"compaction_generation": "3", "release_before_cursor": "50"})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reclaims_wait_when_the_server_cannot_prove_release() {
    let (origin, seen) = mock_server(|method, path, _| match (method, path) {
        ("GET", "/v1/snapshot") => (
            200,
            json!({"high_water_cursor": "80", "record_count": "0", "compaction_supported": false})
                .to_string(),
        ),
        _ => (404, "{}".into()),
    })
    .await;
    let f = fixture_at(&origin);
    let session = Arc::new(open(&f, &f.binding, &[]));
    let reclaims = vec![PhotoReclaim {
        attachment_id: uuid::Uuid::new_v4().to_string(),
        remote_object_id: uuid::Uuid::new_v4().to_string(),
        release_after_cursor: Some("1".into()),
    }];
    reclaim_contact_photos(&session, &reclaims).await.unwrap();
    assert!(seen.lock().unwrap().iter().all(|s| s.method != "DELETE"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storage_policy_reclaim_tombstones_the_local_id_and_completes_without_retry() {
    let remote = uuid::Uuid::new_v4().to_string();
    let route_remote = remote.clone();
    let (origin, seen) = mock_server(move |method, path, _| match (method, path) {
        ("GET", "/v1/snapshot") => (
            200,
            json!({
                "high_water_cursor": "80",
                "record_count": "0",
                "compaction_supported": true,
                "compaction_generation": "3",
            })
            .to_string(),
        ),
        ("GET", path) if path.starts_with("/v1/events") => (
            200,
            json!({"replay_floor_cursor": "50", "events": []}).to_string(),
        ),
        ("DELETE", path) => {
            assert_eq!(path, format!("/v1/attachments/{route_remote}"));
            (
                410,
                json!({"code": "attachment_removed_by_storage_policy"}).to_string(),
            )
        }
        _ => (404, "{}".into()),
    })
    .await;
    let fixture = fixture_at(&origin);
    let session = Arc::new(open(&fixture, &fixture.binding, &[]));
    let source = fixture.dir.path().join("reclaimed-local.txt");
    std::fs::write(&source, b"verified local bytes").unwrap();
    let local = session
        .client
        .prepare_attachment(&source, "text/plain", "reclaimed-local.txt")
        .unwrap()
        .attachment_id;
    let reclaims = vec![PhotoReclaim {
        attachment_id: local.to_string(),
        remote_object_id: remote,
        release_after_cursor: Some("40".into()),
    }];

    reclaim_contact_photos(&session, &reclaims).await.unwrap();

    let state = session.client.attachment_retention_state(local).unwrap();
    assert_eq!(
        state.remote,
        peppy_client_core::RemoteAttachmentState::RemovedByStoragePolicy
    );
    assert!(state.local_available);
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "DELETE")
            .count(),
        1,
        "a typed storage-policy response is terminal rather than retried"
    );
}
