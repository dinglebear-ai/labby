use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;

#[derive(Default)]
struct Source {
    closed: AtomicBool,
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
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(Arc::clone(&self.active))))
    }

    fn mark_accounted(&self) -> bool {
        false
    }

    fn mark_unknown(&self) {
        self.unknown.store(true, Ordering::SeqCst);
    }
}

#[tokio::test(start_paused = true)]
async fn closed_catalog_admission_preserves_pending_batch_until_actual_local_flush() {
    let _catalog_lock = crate::test_support::CATALOG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_for_test();
    let peers = PeerRegistry::default();
    let source = Arc::new(Source::default());
    source.closed.store(true, Ordering::SeqCst);
    peers.set_catalog_drain(Some(source.clone()));
    schedule_catalog_notification(
        &peers,
        CatalogNotificationChanges::new(true, false, false),
        "fixture",
    );
    schedule_catalog_notification(
        &peers,
        CatalogNotificationChanges::new(false, true, false),
        "fixture",
    );
    tokio::time::advance(Duration::from_secs(300)).await;
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert_eq!(peers.catalog_flush_tasks.len(), 1);
    assert!(pending().flush_running);
    assert!(pending().changes.as_ref().unwrap().tools_changed);
    assert!(pending().changes.as_ref().unwrap().resources_changed);

    source.closed.store(false, Ordering::SeqCst);
    // Fixture only: no more emitters are running; wait through real owner exit.
    peers.catalog_flush_tasks.close();
    tokio::time::timeout(Duration::from_secs(300), peers.catalog_flush_tasks.wait())
        .await
        .unwrap();
    assert!(peers.catalog_flush_tasks.is_empty());
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));
    assert!(!pending().flush_running);
    assert!(pending().changes.is_none());
}

#[tokio::test(start_paused = true)]
async fn open_catalog_admission_is_owned_before_task_poll_and_canceled_work_withdraws() {
    let _catalog_lock = crate::test_support::CATALOG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_for_test();
    let peers = PeerRegistry::default();
    let source = Arc::new(Source::default());
    peers.set_catalog_drain(Some(source.clone()));
    schedule_catalog_notification(
        &peers,
        CatalogNotificationChanges::new(true, false, false),
        "fixture",
    );
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    assert_eq!(peers.catalog_flush_tasks.len(), 1);

    source.closed.store(true, Ordering::SeqCst);
    peers.catalog_flush_tasks.close();
    tokio::time::timeout(Duration::from_secs(300), peers.catalog_flush_tasks.wait())
        .await
        .unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));

    source.closed.store(false, Ordering::SeqCst);
    let work = FlushWork::new(Some(source.clone()));
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    drop(work);
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn catalog_shutdown_cannot_certify_a_parked_batch_and_refuses_late_emission() {
    let _catalog_lock = crate::test_support::CATALOG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_for_test();
    let peers = PeerRegistry::default();
    let source = Arc::new(Source::default());
    source.closed.store(true, Ordering::SeqCst);
    peers.set_catalog_drain(Some(source.clone()));
    schedule_catalog_notification(
        &peers,
        CatalogNotificationChanges::new(true, false, false),
        "fixture",
    );
    assert!(!peers.shutdown_catalog_flush(Duration::from_secs(1)).await);
    assert!(peers.catalog_flush_tasks.is_empty());
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    source.closed.store(false, Ordering::SeqCst);
    schedule_catalog_notification(
        &peers,
        CatalogNotificationChanges::new(false, true, false),
        "fixture",
    );
    assert!(peers.catalog_flush_tasks.is_empty());
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    reset_for_test();
}
