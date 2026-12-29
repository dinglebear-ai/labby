use super::*;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[derive(Default)]
struct Source {
    closed: AtomicBool,
    unknown: AtomicBool,
    active: Arc<AtomicUsize>,
}

struct Lease(Arc<AtomicUsize>);
impl labby_runtime::RuntimeDrainLease for Lease {}
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
impl labby_runtime::RuntimeDrainSource for Source {
    fn enter(&self) -> Option<Arc<dyn labby_runtime::RuntimeDrainLease>> {
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(self.active.clone())))
    }
    fn mark_accounted(&self) -> bool {
        unreachable!("a local usage write cannot qualify the full source")
    }
    fn mark_unknown(&self) {
        self.unknown.store(true, Ordering::SeqCst);
    }
}

async fn rows(store: &UsageStore) -> i64 {
    store
        .with_conn(|conn| {
            conn.query_row("SELECT count(*) FROM upstream_calls", [], |row| row.get(0))
                .map_err(sqlite_error)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn detached_record_holds_admission_and_capacity_until_sqlite_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("usage.sqlite3");
    let store = Arc::new(UsageStore::open(path.clone()).await.unwrap());
    let blocker = Connection::open(path).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let source = Arc::new(Source::default());
    store
        .clone()
        .record_detached_with_drain(UpstreamCallRecord::attributed_now(), Some(source.clone()));
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    assert!(!store.flush_pending_writes(Duration::from_millis(25)).await);
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    blocker.execute_batch("ROLLBACK").unwrap();
    assert!(store.flush_pending_writes(Duration::from_secs(2)).await);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));
    assert_eq!(rows(&store).await, 1);
}

#[tokio::test]
async fn closed_admission_withdraws_before_preserving_admitted_rpc_telemetry() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        UsageStore::open(dir.path().join("usage.sqlite3"))
            .await
            .unwrap(),
    );
    let source = Arc::new(Source::default());
    source.closed.store(true, Ordering::SeqCst);
    store
        .clone()
        .record_detached_with_drain(UpstreamCallRecord::attributed_now(), Some(source.clone()));
    assert!(source.unknown.load(Ordering::SeqCst));
    assert!(store.flush_pending_writes(Duration::from_secs(2)).await);
    assert_eq!(rows(&store).await, 1);
}
