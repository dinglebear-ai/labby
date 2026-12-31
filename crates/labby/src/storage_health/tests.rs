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
    let cancel = CancellationToken::new();
    let watching = tokio::spawn(watch_with(
        Arc::new(move || probe.lock().unwrap().clone()),
        Duration::from_millis(10),
        Duration::from_millis(100),
        Arc::clone(&health),
        cancel.clone(),
        None,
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
    cancel.cancel();
    watching.await.unwrap();
}

#[test]
fn strict_probe_refuses_missing_unknown_read_only_and_full_storage() {
    let directories = vec![PathBuf::from("fixture")];
    assert!(storage_problem_with(&directories, true, |_| Ok(None)).is_some());
    assert!(
        storage_problem_with(&directories, true, |_| Err(io::ErrorKind::NotFound.into())).is_some()
    );
    assert!(storage_problem_with(&directories, false, |_| Ok(None)).is_none());
    assert!(storage_problem_with(&[], true, |_| panic!("no directories")).is_some());
    for (available_bytes, read_only, refused) in [
        (LOW_SPACE_BYTES, false, false),
        (LOW_SPACE_BYTES - 1, false, true),
        (LOW_SPACE_BYTES, true, true),
    ] {
        assert_eq!(
            storage_problem_with(&directories, true, |_| Ok(Some(Space {
                available_bytes,
                read_only,
                used_percent: 90,
                total_bytes: available_bytes,
            })))
            .is_some(),
            refused
        );
    }
}

#[tokio::test]
async fn timed_out_candidate_observation_stays_unknown_after_actual_settlement() {
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let mut probe = CandidateStorageProbe::start_with(
        move || {
            wait.recv().unwrap();
            None
        },
        Duration::from_millis(10),
    )
    .unwrap();
    assert!(probe.observe().await.unwrap_err().contains("timed out"));
    assert!(
        probe.probe.is_some(),
        "the actual worker must still be owned"
    );
    release.send(()).unwrap();
    probe.settle().await;
    assert!(probe.probe.is_none());
    assert!(
        probe.observe().await.is_err(),
        "late success isn't timely readiness"
    );
    let mut ready = CandidateStorageProbe::start_with(|| None, Duration::from_secs(1)).unwrap();
    assert!(ready.observe().await.is_ok());
}

#[tokio::test]
async fn disconnected_probe_does_not_qualify_candidate_readiness() {
    let mut probe = CandidateStorageProbe::start_with(
        || panic!("synthetic observer exit"),
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(probe.observe().await.is_err());
}

#[tokio::test]
async fn cancellation_waits_for_timed_out_probe_and_keeps_its_source_lease() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Lease(Arc<AtomicUsize>);
    impl RuntimeDrainLease for Lease {}
    impl Drop for Lease {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    #[derive(Default)]
    struct Source {
        count: Arc<AtomicUsize>,
        unknown: AtomicBool,
    }
    impl RuntimeDrainSource for Source {
        fn enter(&self) -> Option<Arc<dyn RuntimeDrainLease>> {
            self.count.fetch_add(1, Ordering::SeqCst);
            Some(Arc::new(Lease(self.count.clone())))
        }
        fn mark_unknown(&self) {
            self.unknown.store(true, Ordering::SeqCst);
        }
        fn mark_accounted(&self) -> bool {
            panic!("storage watcher cannot prove entire source")
        }
    }
    let source = Arc::new(Source::default());
    let launched = Arc::new(AtomicUsize::new(0));
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let wait = Arc::new(Mutex::new(wait));
    let probe = {
        let launched = launched.clone();
        Arc::new(move || {
            launched.fetch_add(1, Ordering::SeqCst);
            wait.lock().unwrap().recv().unwrap();
            None
        })
    };
    let health = Arc::new(SubsystemHealth::default());
    let cancel = CancellationToken::new();
    let mut watcher = tokio::spawn(watch_with(
        probe,
        Duration::from_millis(10),
        Duration::from_millis(10),
        health,
        cancel.clone(),
        Some(source.clone()),
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        while !source.unknown.load(Ordering::SeqCst) || launched.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(source.count.load(Ordering::SeqCst), 1);
    cancel.cancel();
    assert!(futures::poll!(&mut watcher).is_pending());
    assert_eq!(source.count.load(Ordering::SeqCst), 1);
    assert_eq!(launched.load(Ordering::SeqCst), 1);
    release.send(()).unwrap();
    watcher.await.unwrap();
    assert_eq!(source.count.load(Ordering::SeqCst), 0);
    assert_eq!(launched.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn candidate_observation_uses_actual_selected_local_volume() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().to_path_buf();
    let expected = space(&path)
        .unwrap()
        .is_some_and(|volume| volume.problem().is_none());
    let mut probe = CandidateStorageProbe::start(vec![path.clone()]).unwrap();
    assert_eq!(probe.observe().await.is_ok(), expected);
    probe.settle().await;

    let mut missing = CandidateStorageProbe::start(vec![path.join("missing")]).unwrap();
    assert!(missing.observe().await.is_err());
    missing.settle().await;
}
