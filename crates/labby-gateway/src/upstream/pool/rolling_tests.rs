use super::*;
use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};
use std::sync::atomic::AtomicBool;

#[derive(Default)]
struct Source {
    open: AtomicBool,
    count: Arc<AtomicUsize>,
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
        self.count.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(self.count.clone())))
    }
    fn mark_accounted(&self) -> bool {
        panic!("bulkhead cannot prove whole source")
    }
    fn mark_unknown(&self) {}
}

#[tokio::test]
async fn rolling_permit_survives_queue_and_detached_owner() {
    let source = Arc::new(Source::default());
    source.open.store(true, Ordering::SeqCst);
    let pool = UpstreamPool::new()
        .with_upstream_call_concurrency(1)
        .with_rolling_source(Some(source.clone()));
    let active = pool.acquire_upstream_call_permit("fixture").await.unwrap();
    let mut queued = Box::pin(pool.acquire_upstream_call_permit("fixture"));
    assert!(futures::poll!(&mut queued).is_pending());
    assert_eq!(source.count.load(Ordering::SeqCst), 2);
    source.open.store(false, Ordering::SeqCst);
    assert!(pool.acquire_upstream_call_permit("other").await.is_err());
    assert!(pool.acquire_catalog_fanout_permit().await.is_err());
    assert!(
        pool.try_acquire_upstream_reconnect_permit("other")
            .await
            .is_err()
    );
    let (send, recv) = tokio::sync::oneshot::channel::<()>();
    let detached = tokio::spawn(async move {
        let _active = active;
        recv.await.unwrap();
    });
    assert_eq!(source.count.load(Ordering::SeqCst), 2);
    drop(queued);
    assert_eq!(source.count.load(Ordering::SeqCst), 1);
    send.send(()).unwrap();
    detached.await.unwrap();
    assert_eq!(source.count.load(Ordering::SeqCst), 0);
}
