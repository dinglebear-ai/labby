use super::*;
use std::sync::atomic::AtomicBool;

struct Lease(Arc<AtomicUsize>);
impl labby_runtime::RuntimeDrainLease for Lease {}
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct Source {
    open: AtomicBool,
    completed: Arc<AtomicUsize>,
}
impl labby_runtime::RuntimeDrainSource for Source {
    fn enter(&self) -> Option<Arc<dyn labby_runtime::RuntimeDrainLease>> {
        self.open
            .load(Ordering::SeqCst)
            .then(|| -> Arc<dyn labby_runtime::RuntimeDrainLease> {
                Arc::new(Lease(Arc::clone(&self.completed)))
            })
    }
    fn mark_accounted(&self) -> bool {
        false
    }
    fn mark_unknown(&self) {}
}

#[tokio::test]
async fn background_prune_obeys_admission_and_releases_only_after_work() {
    let dir = tempfile::tempdir().unwrap();
    let store = StepJournalStore::open(dir.path().join("journal.db"))
        .await
        .unwrap();
    let source = Source {
        open: AtomicBool::new(false),
        completed: Arc::new(AtomicUsize::new(0)),
    };
    assert!(
        store
            .prune_with_admission(100, Some(&source))
            .await
            .is_none()
    );
    assert_eq!(source.completed.load(Ordering::SeqCst), 0);

    source.open.store(true, Ordering::SeqCst);
    assert_eq!(
        store
            .prune_with_admission(100, Some(&source))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(source.completed.load(Ordering::SeqCst), 1);
    assert_eq!(store.prune_older_than(100).await.unwrap(), 0);
}

#[tokio::test]
async fn cancelled_prune_waiter_retains_lease_until_sqlite_worker_exits() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let store = StepJournalStore::open(dir.path().join("journal.db"))
        .await
        .unwrap();
    let completed = Arc::new(AtomicUsize::new(0));
    let lease: Arc<dyn labby_runtime::RuntimeDrainLease> = Arc::new(Lease(Arc::clone(&completed)));
    let (started, entered) = tokio::sync::oneshot::channel();
    let (finish, wait) = std::sync::mpsc::channel();
    let waiter = tokio::spawn(async move {
        store
            .with_prune_conn(Some(lease), move |_conn| {
                started.send(()).expect("test waiter present");
                wait.recv_timeout(Duration::from_secs(5))
                    .expect("test releases worker");
                Ok(())
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .unwrap()
        .unwrap();
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    assert_eq!(completed.load(Ordering::SeqCst), 0);

    finish.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while completed.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("actual worker released its lease");
    assert_eq!(completed.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn owned_prune_loop_joins_after_actual_pass_and_stops_next_tick() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        StepJournalStore::open(dir.path().join("journal.db"))
            .await
            .unwrap(),
    );
    let completed = Arc::new(AtomicUsize::new(0));
    let source = Arc::new(Source {
        open: AtomicBool::new(true),
        completed: completed.clone(),
    });
    let cancel = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn(store.run_prune_loop_owned(
        100,
        Duration::from_secs(3600),
        Some(source),
        cancel.clone(),
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        while completed.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.load(Ordering::SeqCst), 1);
}
