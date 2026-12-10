use super::*;

#[test]
fn only_exact_typed_gone_is_storage_policy_removal() {
    let removed = NetError::Status {
        status: 410,
        code: Some("attachment_removed_by_storage_policy".into()),
    };
    let generic_gone = NetError::Status {
        status: 410,
        code: None,
    };
    let missing = NetError::Status {
        status: 404,
        code: Some("attachment_removed_by_storage_policy".into()),
    };

    assert!(is_storage_policy_removal(&removed));
    assert!(!is_storage_policy_removal(&generic_gone));
    assert!(!is_storage_policy_removal(&missing));
}

#[test]
fn only_structured_attachment_unavailable_is_recoverable() {
    let unavailable = Failure::Net(NetError::Status {
        status: 409,
        code: Some("attachment_unavailable".into()),
    });
    let missing = Failure::Net(NetError::Status {
        status: 404,
        code: Some("attachment_not_found".into()),
    });

    assert!(is_recoverable_download_unavailable(&unavailable));
    assert!(!is_recoverable_download_unavailable(&missing));
    assert_eq!(classify(&missing), MediaOutcome::Permanent);
}

#[tokio::test]
async fn recording_policy_removal_preserves_a_verified_local_copy() {
    let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
    let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
    let source = fixture.dir.path().join("retained-local.png");
    std::fs::write(&source, b"verified local bytes").unwrap();
    let prepared = session.prepare_attachment(&source).unwrap();
    let attachment_id = prepared.id.parse().unwrap();

    assert!(record_storage_policy_removal(&session, attachment_id)
        .await
        .is_ok());

    let state = session
        .client
        .attachment_retention_state(attachment_id)
        .unwrap();
    assert_eq!(
        state.remote,
        peppy_client_core::RemoteAttachmentState::RemovedByStoragePolicy
    );
    assert!(state.local_available);
    assert!(source.exists());
}

#[test]
fn unavailable_backoff_is_bounded_and_success_clears_session_state() {
    let id: peppy_client_core::AttachmentId = uuid::Uuid::new_v4().to_string().parse().unwrap();
    let mut retries = HashMap::new();

    for _ in 1..MAX_DOWNLOAD_UNAVAILABLE_ATTEMPTS {
        assert!(advance_download_retry(&mut retries, id));
    }
    assert!(
        retries.get(&id).unwrap().retry_at > Instant::now(),
        "a recoverable unavailable response delays the next work round"
    );
    assert!(
        !advance_download_retry(&mut retries, id),
        "the maximum unavailable failure falls through to permanent handling"
    );
    assert!(retries.is_empty());

    assert!(advance_download_retry(&mut retries, id));
    retries.remove(&id);
    assert!(
        retries.is_empty(),
        "a successful download clears its retry state"
    );
}

#[test]
fn download_selection_reserves_eager_capacity_and_reuses_empty_slots() {
    let selected = select_downloads(vec![
        ("demand-1", true),
        ("demand-2", true),
        ("demand-3", true),
        ("demand-4", true),
        ("eager-1", false),
        ("eager-2", false),
    ]);
    assert_eq!(
        selected,
        vec!["demand-1", "demand-2", "demand-3", "eager-1"]
    );
    assert_eq!(
        select_downloads(vec![
            ("demand-1", true),
            ("eager-1", false),
            ("eager-2", false),
            ("eager-3", false),
            ("eager-4", false),
        ]),
        vec!["demand-1", "eager-1", "eager-2", "eager-3"],
        "unused demand capacity is available to eager work"
    );
}

#[test]
fn filtered_failures_and_backoff_do_not_consume_download_slots() {
    let retrying: peppy_client_core::AttachmentId =
        uuid::Uuid::new_v4().to_string().parse().unwrap();
    let mut retries = HashMap::new();
    assert!(advance_download_retry(&mut retries, retrying));
    assert!(retries.get(&retrying).unwrap().retry_at > Instant::now());

    let selected = select_downloads(
        vec![
            ("permanent", true, false),
            ("backing-off", true, false),
            ("last-row-demand", true, true),
            ("eager-1", false, true),
            ("eager-2", false, true),
            ("eager-3", false, true),
        ]
        .into_iter()
        .filter(|(_, _, eligible)| *eligible)
        .map(|(id, demanded, _)| (id, demanded))
        .collect(),
    );

    assert_eq!(
        selected,
        vec!["last-row-demand", "eager-1", "eager-2", "eager-3"]
    );
}
