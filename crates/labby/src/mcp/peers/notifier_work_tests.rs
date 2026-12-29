use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

#[derive(Default)]
struct Source {
    open: AtomicBool,
    active: Arc<AtomicUsize>,
    unknown: AtomicBool,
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
        if !self.open.load(Ordering::SeqCst) {
            return None;
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(self.active.clone())))
    }
    fn mark_accounted(&self) -> bool {
        false
    }
    fn mark_unknown(&self) {
        self.unknown.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn notifier_waiting_event_stays_unadmitted_and_active_drop_withdraws() {
    let source = Arc::new(Source::default());
    let mut pending = Box::pin(NotifierWork::admit(Some(source.clone())));
    assert!(
        tokio::time::timeout(Duration::from_millis(25), &mut pending)
            .await
            .is_err()
    );
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));
    source.open.store(true, Ordering::SeqCst);
    let mut work = tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    work.complete();
    drop(work);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));
    let work = NotifierWork::admit(Some(source.clone())).await;
    drop(work);
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
}
