use super::super::{RunnerPool, RunnerSpawn, config::PoolConfig};
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Default)]
struct Source {
    open: AtomicBool,
    active: Arc<AtomicUsize>,
    unknown: AtomicBool,
    unknown_while_active: AtomicBool,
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
        Some(Arc::new(Lease(Arc::clone(&self.active))))
    }
    fn mark_accounted(&self) -> bool {
        panic!("local receipt observation must not establish source proof")
    }
    fn mark_unknown(&self) {
        self.unknown.store(true, Ordering::SeqCst);
        if self.active.load(Ordering::SeqCst) > 0 {
            self.unknown_while_active.store(true, Ordering::SeqCst);
        }
    }
}

fn source() -> Arc<Source> {
    let source = Arc::new(Source::default());
    source.open.store(true, Ordering::SeqCst);
    source
}

#[tokio::test]
async fn detached_receipt_owner_survives_initiating_waiter() {
    let source = source();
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
    let receipt = pool.begin_receipt_owner();
    let (send, recv) = tokio::sync::oneshot::channel::<()>();
    let (running_send, running_recv) = tokio::sync::oneshot::channel::<()>();
    let (done_send, done_recv) = tokio::sync::oneshot::channel::<()>();
    let waiter = tokio::spawn(async move {
        tokio::spawn(async move {
            running_send.send(()).unwrap();
            recv.await.unwrap();
            receipt.finish(true);
            done_send.send(()).unwrap();
        })
        .await
        .unwrap();
    });
    // Ensure the receipt is actually owned by the detached child before
    // aborting the waiter, rather than racing its initial scheduling.
    running_recv.await.unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    source.open.store(false, Ordering::SeqCst);
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    send.send(()).unwrap();
    done_recv.await.unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));
}

#[test]
fn dropped_and_failed_receipt_withdraw_proof_before_releasing_owner() {
    for fail in [false, true] {
        let source = source();
        let receipt = CodeModeReceiptOwner::begin(Some(source.clone()));
        assert_eq!(source.active.load(Ordering::SeqCst), 1);
        if fail {
            receipt.finish(false);
        } else {
            drop(receipt);
        }
        assert!(source.unknown.load(Ordering::SeqCst));
        assert!(source.unknown_while_active.load(Ordering::SeqCst));
        assert_eq!(source.active.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn unadmitted_receipt_is_fail_open_but_unknown_before_work() {
    let source = source();
    source.open.store(false, Ordering::SeqCst);
    let receipt = CodeModeReceiptOwner::begin(Some(source.clone()));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(source.unknown.load(Ordering::SeqCst));
    receipt.finish(true);
    assert!(source.unknown.load(Ordering::SeqCst));
}
