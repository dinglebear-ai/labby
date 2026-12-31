use super::*;
use std::sync::Mutex;

#[test]
fn a_normal_directory_has_space_and_takes_a_file() {
    let directory = tempfile::tempdir().unwrap();
    if let Some(space) = space(directory.path()).unwrap() {
        assert!(space.used_percent <= 100 && !space.read_only);
    }
    write_probe(directory.path()).unwrap();
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    let missing = directory.path().join("missing");
    assert!(write_probe(&missing).is_err());
    assert_eq!(storage_problem(&[missing]), None);
}

#[test]
fn full_and_read_only_volumes_are_problems() {
    let space = |available_bytes, read_only| Space {
        available_bytes,
        total_bytes: u64::MAX,
        used_percent: 99,
        read_only,
    };
    assert_eq!(space(LOW_SPACE_BYTES, false).problem(), None);
    let full = space(2048, false).problem().unwrap();
    assert!(full.contains("2 KiB free"), "{full}");
    let read_only = space(u64::MAX, true).problem().unwrap();
    assert!(read_only.contains("read-only"), "{read_only}");
}

#[tokio::test]
async fn a_storage_problem_is_a_degradation_until_it_is_over() {
    async fn wait_for(health: &SubsystemHealth, codes: &[&str]) {
        for _ in 0..500 {
            if health.degraded_codes() == codes {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{:?} is not {codes:?}", health.degraded_codes());
    }
    let answer = Arc::new(Mutex::new(Some("is full".to_owned())));
    let health = Arc::new(SubsystemHealth::default());
    let probe = Arc::clone(&answer);
    let watching = tokio::spawn(watch_with(
        Arc::new(move || probe.lock().unwrap().clone()),
        Duration::from_millis(10),
        Duration::from_millis(100),
        Arc::clone(&health),
    ));
    wait_for(&health, &[STATE_STORAGE_UNWRITABLE]).await;
    assert!(health.degraded_details()[0].1.contains("is full"));
    *answer.lock().unwrap() = None;
    wait_for(&health, &[]).await;
    // A volume that stops answering blocks its probe thread.
    let hanging = answer.lock().unwrap();
    wait_for(&health, &[STATE_STORAGE_UNWRITABLE]).await;
    drop(hanging);
    wait_for(&health, &[]).await;
    watching.abort();
}
