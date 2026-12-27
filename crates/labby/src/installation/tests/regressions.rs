use super::*;

#[test]
fn a_refused_process_learns_who_holds_the_lock() {
    let directory = tempfile::tempdir().unwrap();
    let paths = InstallationPaths::from_root(directory.path().join("root")).unwrap();
    let own = format!("process {} (labby mcp)", std::process::id());
    let held = InstallationLifecycleLock::acquire_daemon_as(&paths, "labby mcp").unwrap();
    let refused = InstallationLifecycleLock::acquire_daemon(&paths).unwrap_err();
    // Windows locks the contents too, so the holder stays unknown there.
    if cfg!(unix) {
        assert!(refused.to_string().contains(&own), "{refused}");
    }
    drop(held);

    // Contents without a running process behind them are not reported.
    for stale in [
        "",
        "process 0 (labby mcp)",
        "process 2147483647 (labby mcp)",
        "junk",
    ] {
        fs::write(paths.lifecycle_lock(), stale).unwrap();
        let file = File::open(paths.lifecycle_lock()).unwrap();
        if cfg!(unix) {
            assert_eq!(read_lock_holder(file), None, "{stale}");
        }
    }
    InstallationLifecycleLock::acquire_offline(&paths).unwrap();
}
