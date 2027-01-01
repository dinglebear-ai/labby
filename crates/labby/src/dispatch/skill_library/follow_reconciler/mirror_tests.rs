//! Reconciliation against a real access store.

use super::*;
use crate::access::test_support::revoked_mirrors;

#[tokio::test]
async fn reconciliation_drains_640_due_mirrors_in_ten_bounded_batches() {
    let (directory, store) = revoked_mirrors(640).await;
    let runtime = AccessRuntime::initialize(directory.path().join("access.db")).await;
    let artifacts = Arc::new(
        labby_runtime::artifacts::ArtifactStore::new(directory.path().join("artifacts")).unwrap(),
    );
    let started = tokio::time::Instant::now();
    reconcile_due_mirrors(
        &store,
        &runtime,
        &artifacts,
        30,
        10,
        started + Duration::from_secs(10),
    )
    .await
    .unwrap();
    let elapsed = started.elapsed();
    for index in 0..640 {
        let row = store
            .managed_artifact_mirror(format!("mirror-{index:03}"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            row.status,
            ManagedArtifactMirrorStatus::Removed,
            "{}",
            row.mirror_id
        );
    }
    let due = store
        .managed_artifact_mirrors_for_reconciliation(10, 64)
        .await
        .unwrap();
    assert_eq!(due.len(), 0);
    eprintln!("640 revoked mirrors removed in {elapsed:?}");
}
