use super::idle_session_inventory;

#[test]
fn only_absence_of_every_session_database_artifact_is_idle() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("agent-host");
    std::fs::create_dir(&home).unwrap();
    assert!(idle_session_inventory(dir.path()));
    for name in [
        "sessions.sqlite3",
        "sessions.sqlite3-wal",
        "sessions.sqlite3-shm",
        "sessions.sqlite3-journal",
        "devices.json",
    ] {
        let path = home.join(name);
        std::fs::write(&path, []).unwrap();
        assert!(!idle_session_inventory(dir.path()));
        std::fs::remove_file(path).unwrap();
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(home.join("missing"), home.join("sessions.sqlite3")).unwrap();
        assert!(!idle_session_inventory(dir.path()));
    }
}
