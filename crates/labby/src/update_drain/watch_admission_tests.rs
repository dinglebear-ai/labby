use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;

#[derive(Default)]
struct Source {
    open: AtomicBool,
    active: Arc<AtomicUsize>,
    attempted: AtomicUsize,
}

struct Lease(Arc<AtomicUsize>);
impl RuntimeDrainLease for Lease {}
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl RuntimeDrainSource for Source {
    fn enter(&self) -> Option<Arc<dyn RuntimeDrainLease>> {
        self.attempted.fetch_add(1, Ordering::SeqCst);
        if !self.open.load(Ordering::SeqCst) {
            return None;
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(Arc::clone(&self.active))))
    }

    fn mark_accounted(&self) -> bool {
        false
    }

    fn mark_unknown(&self) {}
}

#[tokio::test]
async fn watcher_keeps_pending_burst_during_closed_admission() {
    let source = Arc::new(Source::default());
    let admission: Arc<dyn RuntimeDrainSource> = source.clone();
    let mut pending = Box::pin(wait_for_admission(Some(&admission)));
    assert!(
        tokio::time::timeout(Duration::from_millis(25), &mut pending)
            .await
            .is_err()
    );
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert_ne!(source.attempted.load(Ordering::SeqCst), 0);
    source.open.store(true, Ordering::SeqCst);
    let lease = tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    let background = lease.clone();
    drop(lease);
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    drop(background);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn unconfigured_watchers_continue_without_source() {
    assert!(wait_for_admission(None).await.is_none());
}
