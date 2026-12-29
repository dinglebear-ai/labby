use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[tokio::test]
async fn local_gateway_refusal_precedes_any_manager_or_store_construction() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory
        .path()
        .canonicalize()
        .unwrap()
        .join("isolated-home");
    // If manager construction happened, its ordinary SQLite/config/OAuth
    // paths could create this installation. The owned boundary must return
    // the original admission failure without opening anything.
    let _home = crate::dispatch::helpers::TestLabHomeGuard::set(root.clone());
    let called = AtomicBool::new(false);
    let result = build_manager_admitted(&LabConfig::default(), true, || {
        called.store(true, Ordering::SeqCst);
        anyhow::bail!("fixture local owner unavailable")
    })
    .await;
    let error = result.err().expect("local owner refusal");
    assert!(called.load(Ordering::SeqCst));
    assert_eq!(error.to_string(), "fixture local owner unavailable");
    assert!(!root.exists());
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}
