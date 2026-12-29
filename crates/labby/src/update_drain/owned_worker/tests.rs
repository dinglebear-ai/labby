use super::*;
use tokio::sync::oneshot;

#[tokio::test]
async fn held_callback_cannot_start_after_owner_drop() {
    let called = Arc::new(AtomicBool::new(false));
    let owner = OwnedBackgroundWorker::new();
    let launch = owner.launcher_with({
        let called = called.clone();
        move |_| async move {
            called.store(true, Ordering::SeqCst);
        }
    });
    drop(owner);
    launch();
    tokio::task::yield_now().await;
    assert!(!called.load(Ordering::SeqCst));
}

#[tokio::test]
async fn timeout_retains_worker_and_late_launch_is_closed() {
    let owner = OwnedBackgroundWorker::new();
    let (began, started) = oneshot::channel();
    let (release, held) = oneshot::channel();
    owner.launcher_with(move |cancel| async move {
        began.send(()).unwrap();
        cancel.cancelled().await;
        held.await.unwrap();
    })();
    started.await.unwrap();
    assert!(!owner.shutdown(Duration::from_millis(1)).await);
    assert!(owner.inner.task.lock().await.is_some());

    let called = Arc::new(AtomicBool::new(false));
    owner.launcher_with({
        let called = called.clone();
        move |_| async move {
            called.store(true, Ordering::SeqCst);
        }
    })();
    release.send(()).unwrap();
    assert!(owner.shutdown(Duration::from_secs(1)).await);
    assert!(owner.inner.task.lock().await.is_none());
    assert!(!called.load(Ordering::SeqCst));
}
