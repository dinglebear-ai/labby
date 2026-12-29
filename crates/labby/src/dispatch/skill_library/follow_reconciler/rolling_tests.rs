use super::*;
use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Source {
    open: AtomicBool,
    active: Arc<AtomicUsize>,
    tried: Notify,
    unknown: AtomicUsize,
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
        self.tried.notify_one();
        if !self.open.load(Ordering::SeqCst) {
            return None;
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(self.active.clone())))
    }
    fn mark_accounted(&self) -> bool {
        panic!("a component cannot establish source proof")
    }
    fn mark_unknown(&self) {
        self.unknown.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn closed_admission_skips_tick_and_shutdown_joins_admitted_tick() {
    let source = Arc::new(Source::default());
    let entered = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let runs = Arc::new(AtomicUsize::new(0));
    let cancel = CancellationToken::new();
    let task = tokio::spawn(run_ticks(
        cancel.clone(),
        Some(source.clone()),
        Duration::from_millis(1),
        {
            let (entered, finish, runs) = (entered.clone(), finish.clone(), runs.clone());
            move || {
                let (entered, finish, runs) = (entered.clone(), finish.clone(), runs.clone());
                async move {
                    runs.fetch_add(1, Ordering::SeqCst);
                    entered.notify_one();
                    finish.notified().await;
                    true
                }
            }
        },
    ));
    tokio::time::timeout(Duration::from_secs(2), source.tried.notified())
        .await
        .unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    source.open.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    cancel.cancel();
    assert!(!task.is_finished());
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    finish.notify_one();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn observed_nonempty_or_uncertain_work_withdraws_existing_evidence() {
    let source = Arc::new(Source::default());
    let drain: Arc<dyn RuntimeDrainSource> = source.clone();
    assert_eq!(source.unknown.load(Ordering::SeqCst), 0);
    withdraw_for_work(Some(&drain));
    assert_eq!(source.unknown.load(Ordering::SeqCst), 1);
}
