use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_batches_publish_in_core_order() {
    let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
    let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let first_session = session.clone();
    let first = tokio::spawn(async move {
        apply_batch(&first_session, async {
            let _ = started_tx.send(());
            let _ = release_rx.await;
            Ok(peppy_client_core::ApplyReport {
                snapshot_remaining: 10,
                ..Default::default()
            })
        })
        .await
        .unwrap()
    });
    started_rx.await.unwrap();
    let (second_tx, mut second_rx) = tokio::sync::oneshot::channel();
    let second_session = session.clone();
    let second = tokio::spawn(async move {
        apply_batch(&second_session, async {
            let _ = second_tx.send(());
            Ok(peppy_client_core::ApplyReport::default())
        })
        .await
        .unwrap()
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut second_rx)
            .await
            .is_err()
    );
    release_tx.send(()).unwrap();
    first.await.unwrap();
    second_rx.await.unwrap();
    second.await.unwrap();
    assert!(!session.snapshot_applying());
}
