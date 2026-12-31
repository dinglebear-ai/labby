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
        panic!("pool cannot prove whole source")
    }
    fn mark_unknown(&self) {}
}

#[tokio::test]
async fn rolling_counts_queue_and_denies_new_work_before_spawn() {
    let source = Arc::new(Source::default());
    source.open.store(true, Ordering::SeqCst);
    let mut pool = RunnerPool::with_config_and_spawn(
        PoolConfig {
            size: 0,
            recycle_after: 100,
            max_overflow: 1,
        },
        RunnerSpawn {
            program: "unused".into(),
            args: vec![],
        },
        None,
    );
    pool.set_rolling_source(source.clone());
    let _held = pool.admission.admit(None, false).await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut queued = Box::pin(pool.checkout_for(None, false, deadline));
    assert!(futures::poll!(&mut queued).is_pending());
    assert_eq!(source.count.load(Ordering::SeqCst), 1);
    source.open.store(false, Ordering::SeqCst);
    let result = pool.checkout_for(None, false, deadline).await;
    assert!(matches!(result, Err(error) if error.kind() == "not_available"));
    assert_eq!(source.count.load(Ordering::SeqCst), 1);
    drop(queued);
    assert_eq!(source.count.load(Ordering::SeqCst), 0);
}
