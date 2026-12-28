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
