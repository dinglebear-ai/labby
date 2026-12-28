use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;

#[derive(Default)]
struct Source {
    count: Arc<AtomicUsize>,
    closed: AtomicBool,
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
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        self.count.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(Arc::clone(&self.count))))
    }

    fn mark_accounted(&self) -> bool {
        unreachable!("local retirement never proves remote completion")
    }

    fn mark_unknown(&self) {
        self.unknown.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn old_pool_retirement_retains_admission_until_local_exit() {
    let source = Arc::new(Source::default());
    let tracker = TaskTracker::new();
    let admission = RetirementAdmission::new(Some(source.clone())).unwrap();
    let (finish, wait) = tokio::sync::oneshot::channel::<()>();
    let task = admission.spawn(&tracker, async move {
        wait.await.unwrap();
    });
    assert_eq!(source.count.load(Ordering::SeqCst), 1);
    assert_eq!(tracker.len(), 1);
    source.closed.store(true, Ordering::SeqCst);
    assert!(RetirementAdmission::new(Some(source.clone())).is_err());
    finish.send(()).unwrap();
    task.await.unwrap();
    assert_eq!(source.count.load(Ordering::SeqCst), 0);
    assert!(tracker.is_empty());
    assert!(!source.unknown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn aborted_retirement_withdraws_proof_even_before_initial_poll() {
    let source = Arc::new(Source::default());
    let tracker = TaskTracker::new();
    let admission = RetirementAdmission::new(Some(source.clone())).unwrap();
    let task = admission.spawn(&tracker, std::future::pending());
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.count.load(Ordering::SeqCst), 0);
    assert!(tracker.is_empty());
}

#[tokio::test]
async fn unpublished_replacement_releases_admission_without_claiming_retirement() {
    let source = Arc::new(Source::default());
    let admission = RetirementAdmission::new(Some(source.clone())).unwrap();
    drop(admission);
    assert_eq!(source.count.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));
}
