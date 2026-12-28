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

#[tokio::test(flavor = "current_thread")]
async fn replacement_retains_actual_previous_publication_even_if_preparation_saw_none() {
    use crate::{gateway::runtime::GatewayRuntimeHandle, upstream::pool::UpstreamPool};

    let runtime = GatewayRuntimeHandle::default();
    let source = Arc::new(Source::default());
    assert!(runtime.current_pool_sync().is_none());
    let admission = RetirementAdmission::new(Some(source.clone())).unwrap();
    let old = Arc::new(UpstreamPool::new());
    runtime.swap(Some(old)).await;
    let fresh = Arc::new(UpstreamPool::new());
    runtime
        .swap_and_retire(Some(fresh.clone()), admission)
        .await;
    assert!(Arc::ptr_eq(&runtime.current_pool_sync().unwrap(), &fresh));
    assert_eq!(source.count.load(Ordering::SeqCst), 1);
    assert_eq!(runtime.retired_pools.len(), 1);
    runtime.retired_pools.close();
    runtime.retired_pools.wait().await;
    assert_eq!(source.count.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn republication_of_same_pool_releases_admission_without_retirement() {
    use crate::{gateway::runtime::GatewayRuntimeHandle, upstream::pool::UpstreamPool};

    let runtime = GatewayRuntimeHandle::default();
    let source = Arc::new(Source::default());
    let pool = Arc::new(UpstreamPool::new());
    runtime.swap(Some(pool.clone())).await;
    runtime
        .swap_and_retire(
            Some(pool),
            RetirementAdmission::new(Some(source.clone())).unwrap(),
        )
        .await;
    assert_eq!(source.count.load(Ordering::SeqCst), 0);
    assert!(runtime.retired_pools.is_empty());
    assert!(!source.unknown.load(Ordering::SeqCst));
}
