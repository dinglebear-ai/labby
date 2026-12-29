use super::*;

#[derive(Default)]
struct Source {
    known: AtomicBool,
    open: AtomicBool,
    accounted: AtomicBool,
    unknown: AtomicBool,
    shutdown: AtomicBool,
    entered: AtomicUsize,
}

struct Lease;
impl RuntimeDrainLease for Lease {}

impl RuntimeDrainSource for Source {
    fn enter(&self) -> Option<Arc<dyn RuntimeDrainLease>> {
        if !self.open.load(Ordering::SeqCst) {
            return None;
        }
        self.entered.fetch_add(1, Ordering::SeqCst);
        // The unused proof must already be withdrawn before real work enters.
        assert!(!self.accounted.load(Ordering::SeqCst));
        Some(Arc::new(Lease))
    }

    fn baseline_known(&self) -> bool {
        self.known.load(Ordering::SeqCst)
    }

    fn mark_accounted(&self) -> bool {
        assert!(self.known.load(Ordering::SeqCst));
        if self.unknown.load(Ordering::SeqCst) {
            return false;
        }
        self.accounted.store(true, Ordering::SeqCst);
        true
    }

    fn mark_unknown(&self) {
        self.accounted.store(false, Ordering::SeqCst);
        self.unknown.store(true, Ordering::SeqCst);
        self.shutdown.store(false, Ordering::SeqCst);
    }

    fn mark_shutdown_settled(&self) -> bool {
        assert!(self.accounted.load(Ordering::SeqCst));
        assert!(!self.unknown.load(Ordering::SeqCst));
        self.shutdown.store(true, Ordering::SeqCst);
        true
    }
}

fn pool() -> RunnerPool {
    RunnerPool::with_config_and_spawn(
        PoolConfig {
            size: 2,
            recycle_after: 100,
            max_overflow: 1,
        },
        RunnerSpawn {
            program: "must-not-spawn".into(),
            args: vec![],
        },
        None,
    )
}

#[tokio::test]
async fn known_candidate_with_closed_admission_accounts_exact_unused_owner() {
    let source = Arc::new(Source::default());
    source.known.store(true, Ordering::SeqCst);
    let mut pool = pool();
    assert!(pool.attach_rolling_source_and_qualify_unused(source.clone()));
    assert!(source.accounted.load(Ordering::SeqCst));
    assert_eq!(source.entered.load(Ordering::SeqCst), 0);
    assert!(!source.shutdown.load(Ordering::SeqCst));
    pool.shutdown().await;
    assert!(source.shutdown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn unknown_predecessor_cannot_account_or_settle_unused_slots() {
    let source = Arc::new(Source::default());
    let mut pool = pool();
    assert!(!pool.attach_rolling_source_and_qualify_unused(source.clone()));
    pool.shutdown().await;
    assert!(!source.accounted.load(Ordering::SeqCst));
    assert!(!source.shutdown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn actual_receipt_work_withdraws_before_enter_and_stays_unknown_after_completion() {
    let source = Arc::new(Source::default());
    source.known.store(true, Ordering::SeqCst);
    source.open.store(true, Ordering::SeqCst);
    let mut pool = pool();
    assert!(pool.attach_rolling_source_and_qualify_unused(source.clone()));
    let owner = pool.begin_receipt_owner();
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.entered.load(Ordering::SeqCst), 1);
    owner.finish(true);
    pool.shutdown().await;
    assert!(!source.accounted.load(Ordering::SeqCst));
    assert!(!source.shutdown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn historically_used_or_replaced_owner_cannot_requalify_empty_pool() {
    let source = Arc::new(Source::default());
    source.known.store(true, Ordering::SeqCst);
    let mut pool = pool();
    // Exercise the real broker's pre-run withdrawal hook before attaching.
    pool.withdraw_unused_qualification();
    assert!(!pool.attach_rolling_source_and_qualify_unused(source.clone()));
    assert!(source.unknown.load(Ordering::SeqCst));
    let replacement = Arc::new(Source::default());
    replacement.known.store(true, Ordering::SeqCst);
    assert!(!pool.attach_rolling_source_and_qualify_unused(replacement.clone()));
    pool.shutdown().await;
    assert!(replacement.unknown.load(Ordering::SeqCst));
    assert!(!replacement.shutdown.load(Ordering::SeqCst));
}
