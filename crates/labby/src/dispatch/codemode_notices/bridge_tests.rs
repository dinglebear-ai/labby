use super::*;
use crate::installation::{
    InstallationPaths,
    bridge_lock::{BridgeLease, RecoveryLease},
};

#[tokio::test]
async fn bridge_lock_survives_timed_out_actual_sqlite_worker() {
    let directory = tempfile::tempdir().unwrap();
    let paths = InstallationPaths::from_root(directory.path()).unwrap();
    let lease = Arc::new(BridgeLease::acquire(&paths).unwrap());
    let store = NoticeStore::open_bridge_installation(lease).await.unwrap();
    let (started, active) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let clone = store.clone();
    let task = tokio::spawn(async move {
        clone
            .run(move |db| {
                started.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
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
    assert!(task.await.unwrap().is_err(), "caller deadline must expire");
    drop(store);
    assert!(
        RecoveryLease::acquire(&paths).is_err(),
        "actual SQLite owner must retain bridge lock"
    );
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if RecoveryLease::acquire(&paths).is_ok() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("actual SQLite worker releases bridge lock");
}
