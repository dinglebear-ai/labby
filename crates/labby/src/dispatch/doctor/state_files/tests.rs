use super::*;

fn database(path: &Path, version: i64, write_ahead_log: bool) {
    let connection = Connection::open(path).unwrap();
    if write_ahead_log {
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .unwrap();
    }
    connection
        .execute_batch("CREATE TABLE example (id INTEGER)")
        .unwrap();
    connection
        .pragma_update(None, "user_version", version)
        .unwrap();
}

fn entries(directory: &Path) -> Vec<std::ffi::OsString> {
    let mut entries = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    entries.sort();
    entries
}

#[test]
fn usable_databases_pass_and_nothing_is_created() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("missing and spaced?#.db");
    assert_eq!(check_database(&path, Some(1)), Ok(()));
    std::fs::write(&path, "").unwrap();
    assert_eq!(check_database(&path, Some(1)), Ok(()));
    for write_ahead_log in [false, true] {
        std::fs::remove_file(&path).unwrap();
        database(&path, 3, write_ahead_log);
        assert_eq!(check_database(&path, Some(3)), Ok(()));
        assert_eq!(check_database(&path, None), Ok(()));
        assert_eq!(entries(directory.path()).len(), 1);
        let newer = check_database(&path, Some(2)).unwrap_err();
        assert!(newer.contains("schema version 3"), "{newer}");
    }
    // Open and mid-transaction in a server.
    let server = Connection::open(&path).unwrap();
    server
        .execute_batch("BEGIN IMMEDIATE; INSERT INTO example VALUES (1)")
        .unwrap();
    assert_eq!(check_database(&path, Some(3)), Ok(()));
}

#[test]
fn unreadable_databases_are_problems() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.db");
    std::fs::write(&path, [0x5a; 20_000]).unwrap();
    assert!(check_database(&path, None).is_err());
    std::fs::write(&path, "SQLite format 3\0").unwrap();
    assert!(check_database(&path, None).is_err());
    // A valid header in front of a destroyed schema.
    std::fs::remove_file(&path).unwrap();
    database(&path, 1, false);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[100..4096].fill(0x5a);
    std::fs::write(&path, bytes).unwrap();
    assert!(check_database(&path, None).is_err());
    assert!(check_database(directory.path(), None).is_err());
}
