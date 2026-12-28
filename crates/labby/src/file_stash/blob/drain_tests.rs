use super::*;

#[tokio::test]
async fn stash_upload_io_lease_survives_cancelled_waiter() {
    struct Lease;
    impl RuntimeDrainLease for Lease {}
    let lease = Arc::new(Lease);
    let weak = Arc::downgrade(&lease);
    let file = tempfile::tempfile().unwrap();
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let waiter = tokio::spawn(upload_io(Some(lease), move || {
        entered.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        file.sync_all()
            .map_err(|_| FileStashStoreError::Unavailable)
    }));
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    assert!(weak.upgrade().is_some());
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while weak.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
