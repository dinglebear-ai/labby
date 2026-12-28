use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;

#[derive(Default)]
struct Source {
    open: AtomicBool,
    admitted: Arc<AtomicUsize>,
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
        self.admitted.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(Arc::clone(&self.admitted))))
    }

    fn mark_accounted(&self) -> bool {
        false
    }

    fn mark_unknown(&self) {}
}

#[tokio::test]
async fn native_watcher_defers_startup_burst_until_admitted() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("skills");
    let source = Arc::new(Source::default());
    let count = Arc::clone(&source.admitted);
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    imp::spawn(
        home.path().to_path_buf(),
        root,
        Box::new(move |lease| {
            let tx = tx.clone();
            let count = Arc::clone(&count);
            Box::pin(async move {
                assert!(lease.is_some());
                assert_eq!(count.load(Ordering::SeqCst), 1);
                drop(lease);
                tx.send(()).await.unwrap();
            })
        }),
        Some(source.clone()),
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .is_err()
    );
    assert_eq!(source.admitted.load(Ordering::SeqCst), 0);
    source.open.store(true, Ordering::SeqCst);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap(),
        Some(())
    );
    assert_eq!(source.admitted.load(Ordering::SeqCst), 0);
}
