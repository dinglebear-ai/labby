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
        "usage.sqlite3",
        "usage.sqlite3-wal",
        "usage.sqlite3-shm",
        "usage.sqlite3-journal",
        "usage-waiting.json",
        "unfinished-moves.json",
    ] {
        let path = home.join(name);
        std::fs::write(&path, []).unwrap();
        assert!(!idle_session_inventory(dir.path()));
        std::fs::remove_file(path).unwrap();
    }
    for name in ["incoming", "moved", "workspaces"] {
        let path = home.join(name);
        std::fs::create_dir(&path).unwrap();
        assert!(!idle_session_inventory(dir.path()));
        std::fs::remove_dir(path).unwrap();
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(home.join("missing"), home.join("sessions.sqlite3")).unwrap();
        assert!(!idle_session_inventory(dir.path()));
    }
}

#[cfg(unix)]
#[test]
fn candidate_reads_real_account_inventory_without_creating_or_mutating_files() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("agent-host");
    let database = home.join("accounts.sqlite3");
    assert!(!super::immutable_account_inventory_empty(&database));
    assert!(!database.exists());
    drop(super::open_accounts(&home, &[]).unwrap());
    let before = std::fs::read(&database).unwrap();
    let files = || {
        let mut names: Vec<_> = std::fs::read_dir(&home)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let inventory = files();
    assert!(super::immutable_account_inventory_empty(&database));
    assert_eq!(inventory, files());
    assert_eq!(before, std::fs::read(&database).unwrap());
    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar = home.join(format!("accounts.sqlite3{suffix}"));
        std::fs::write(&sidecar, b"unverified").unwrap();
        assert!(!super::immutable_account_inventory_empty(&database));
        std::fs::remove_file(sidecar).unwrap();
    }
    let db = rusqlite::Connection::open(&database).unwrap();
    db.execute("INSERT INTO shared(id) VALUES ('fixture')", [])
        .unwrap();
    drop(db);
    assert!(!super::immutable_account_inventory_empty(&database));
}
