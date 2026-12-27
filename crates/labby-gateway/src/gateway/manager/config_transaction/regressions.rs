use super::*;

#[test]
fn host_change_waits_for_the_lease_and_never_runs_without_it() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("home").join("config.toml");
    // No holder: runs at once, also before the directory exists.
    assert_eq!(with_config_mutation_lease(&config, || 7).unwrap(), 7);

    let mut holder = RwLock::new(open_config_mutation_lock(&mutation_lock_path(&config)).unwrap());
    let held = holder.write().unwrap();
    let mut ran = false;
    let error = with_config_mutation_lease_within(&config, Duration::from_millis(50), || {
        ran = true;
    })
    .unwrap_err();
    assert_eq!(error.kind(), "service_unavailable");
    assert!(!ran);

    let waiting = {
        let config = config.clone();
        std::thread::spawn(move || with_config_mutation_lease(&config, Instant::now).unwrap())
    };
    std::thread::sleep(Duration::from_millis(100));
    let released = Instant::now();
    drop(held);
    assert!(waiting.join().unwrap() >= released);
}
