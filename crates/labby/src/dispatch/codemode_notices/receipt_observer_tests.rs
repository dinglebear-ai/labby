use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use crate::dispatch::codemode_notices::{NoticeStore, prune};

#[derive(Default)]
struct Source {
    closed: AtomicBool,
    active: Arc<AtomicUsize>,
    unknown: AtomicBool,
    active_at_withdrawal: AtomicUsize,
    attempts: AtomicUsize,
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
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(Arc::clone(&self.active))))
    }

    fn mark_accounted(&self) -> bool {
        unreachable!("local receipt observation must not account the entire source")
    }

    fn mark_unknown(&self) {
        self.active_at_withdrawal
            .store(self.active.load(Ordering::SeqCst), Ordering::SeqCst);
        self.unknown.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn receipt_observer_withdraws_on_gc_from_an_ordinary_store_clone_before_lease_drop() {
    let store = NoticeStore::memory().unwrap();
    let source = Arc::new(Source::default());
    let clone = store.clone();
    store.bind_event_receipts(source.clone()).await.unwrap();
    assert!(!source.unknown.load(Ordering::SeqCst));
    clone
        .run(|db| {
            // Simulate a previously offered exact claim and an ordinary
            // registration/publish prune; no remote send or provider involved.
            db.execute(
                "INSERT INTO agent_event_attempt_receipts VALUES('token','sub','notice',1,1)",
                [],
            )?;
            prune(db, 1)?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active_at_withdrawal.load(Ordering::SeqCst), 1);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn observer_checks_uncleared_baseline_before_new_attempts() {
    let store = NoticeStore::memory().unwrap();
    store
        .run(|db| {
            db.execute(
                "INSERT INTO agent_event_attempt_receipts VALUES('token','sub','notice',1,0)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let source = Arc::new(Source::default());
    store.bind_event_receipts(source.clone()).await.unwrap();
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active_at_withdrawal.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn closed_admission_withdraws_before_unowned_store_work_but_allows_owned_settlement() {
    let store = NoticeStore::memory().unwrap();
    let source = Arc::new(Source::default());
    store.bind_event_receipts(source.clone()).await.unwrap();
    let lease = source.enter().unwrap();
    source.closed.store(true, Ordering::SeqCst);
    let attempts = source.attempts.load(Ordering::SeqCst);
    store
        .run_event_settled_retaining(Some(lease), |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(source.attempts.load(Ordering::SeqCst), attempts);
    assert!(!source.unknown.load(Ordering::SeqCst));
    let check = source.clone();
    store
        .run(move |_| {
            assert!(check.unknown.load(Ordering::SeqCst));
            Ok(())
        })
        .await
        .unwrap();
    assert!(source.unknown.load(Ordering::SeqCst));
    // A clean durable census cannot erase process-local withdrawn proof.
    let snapshot = store.event_receipt_snapshot().await.unwrap();
    assert_eq!(
        snapshot,
        ReceiptEvidence {
            unknown: false,
            open: false
        }
    );
    assert!(source.unknown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn failed_store_work_withdraws_before_lease_drop() {
    let store = NoticeStore::memory().unwrap();
    let source = Arc::new(Source::default());
    store.bind_event_receipts(source.clone()).await.unwrap();
    let result = store.run::<()>(|_| Err(NoticeError::Unavailable)).await;
    assert!(result.is_err());
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active_at_withdrawal.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn caller_deadline_keeps_actual_sqlite_worker_admitted_through_late_unknown_commit() {
    use std::time::Duration;

    let store = NoticeStore::memory().unwrap();
    let source = Arc::new(Source::default());
    store.bind_event_receipts(source.clone()).await.unwrap();
    let (started, active) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let clone = store.clone();
    let task = tokio::spawn(async move {
        clone
            .run(move |db| {
                started.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(3)).unwrap();
                db.execute(
                    "UPDATE agent_event_delivery_proof SET escaped_unknown=1 WHERE id=1",
                    [],
                )?;
                Ok(())
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), active)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    assert_eq!(task.await.unwrap(), Err(NoticeError::Deadline));
    // The response deadline is not the actual durable operation's exit.
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    release.send(()).unwrap();
    store.await_idle().await.unwrap();
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active_at_withdrawal.load(Ordering::SeqCst), 1);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn candidate_receipt_baseline_binds_all_clones_without_entering_closed_gate() {
    let store = NoticeStore::memory().unwrap();
    let clone = store.clone();
    let source = Arc::new(Source::default());
    source.closed.store(true, Ordering::SeqCst);
    let baseline = store.bind_event_receipts(source.clone()).await.unwrap();
    assert_eq!(
        baseline,
        ReceiptEvidence {
            unknown: false,
            open: false
        }
    );
    assert_eq!(source.attempts.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));
    assert_eq!(clone.event_receipt_snapshot().await.unwrap(), baseline);
    assert_eq!(source.attempts.load(Ordering::SeqCst), 0);
    let replacement = Arc::new(Source::default());
    assert_eq!(
        clone.bind_event_receipts(replacement.clone()).await,
        Err(NoticeError::Unavailable)
    );
    assert!(source.unknown.load(Ordering::SeqCst));
    assert!(replacement.unknown.load(Ordering::SeqCst));
    let original = source.clone();
    clone
        .run(move |_| {
            assert!(original.unknown.load(Ordering::SeqCst));
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(source.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(replacement.attempts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn receipt_snapshot_reports_open_and_sticky_unknown_without_new_admission() {
    let store = NoticeStore::memory().unwrap();
    store
        .run(|db| {
            db.execute(
                "UPDATE agent_event_delivery_proof SET escaped_unknown=1 WHERE id=1",
                [],
            )?;
            db.execute(
                "INSERT INTO agent_event_attempt_receipts VALUES('token','sub','notice',1,0)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let source = Arc::new(Source::default());
    source.closed.store(true, Ordering::SeqCst);
    let baseline = store.bind_event_receipts(source.clone()).await.unwrap();
    assert_eq!(
        baseline,
        ReceiptEvidence {
            unknown: true,
            open: true
        }
    );
    assert_eq!(source.attempts.load(Ordering::SeqCst), 0);
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(store.event_receipt_snapshot().await.unwrap(), baseline);
}
