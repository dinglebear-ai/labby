//! Upgrading a database that a release before replaced files and text search
//! wrote.

use super::*;

fn legacy_v5() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    // What later versions added is only in their own steps.
    connection.execute_batch(SCHEMA).unwrap();
    connection.execute_batch(MIGRATE_V4_TO_V5).unwrap();
    connection.execute_batch("INSERT INTO stash_metadata VALUES(1,5,'labby-file-stash-v5-artifacts','legacy-snapshot',1234);
INSERT INTO files VALUES('file-one','owner-one','plan.html','artifacts/plan.html',17,'blob-new',1,1,2,'artifacts','text/html',NULL,'codex',0);
INSERT INTO artifacts VALUES('file-one','owner-one','artifact-one','Plan','codex','ahp-session:/s','ahp-chat:/c','digest',2,2);
INSERT INTO file_versions VALUES('blob-old','file-one','owner-one',1,5,'text/html',1);
INSERT INTO grants VALUES('grant-one','file-one','other-one','active',1,NULL);
INSERT INTO links VALUES('hash-one','download','owner-one','file-one','','',NULL,NULL,NULL,9999999999,1,NULL);
INSERT INTO pending_uploads VALUES('upload-one','owner-one','draft.md','draft.md',23,'pending',9999999999,1,1,'','text/markdown',60,NULL);
PRAGMA application_id=1279677233; PRAGMA user_version=5;").unwrap();
    connection
}

/// Every table, index and trigger by name, and every column of every table.
fn shape(connection: &Connection) -> Vec<(String, Vec<(String, String)>)> {
    let names = connection
        .prepare(
            "SELECT type||' '||name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY 1",
        )
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    names
        .into_iter()
        .map(|name| {
            let columns = name.strip_prefix("table ").map_or_else(Vec::new, |table| {
                connection
                    .prepare(&format!("PRAGMA table_info({table})"))
                    .unwrap()
                    .query_map([], |row| Ok((row.get(1)?, row.get(2)?)))
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap()
            });
            (name, columns)
        })
        .collect()
}

#[test]
fn v5_migration_keeps_every_row_and_matches_a_new_database() {
    let mut connection = legacy_v5();
    connection
        .pragma_update(None, "foreign_keys", true)
        .unwrap();
    migrate(&mut connection, "legacy-snapshot").unwrap();
    let kept: (i64, i64, i64, i64, Option<String>, i64, i64) = connection
        .query_row(
            "SELECT (SELECT COUNT(*) FROM files WHERE agent_access=0),(SELECT version FROM artifacts),(SELECT COUNT(*) FROM file_versions WHERE saved_by IS NULL),(SELECT COUNT(*) FROM grants)+(SELECT COUNT(*) FROM links),(SELECT replaces FROM pending_uploads),(SELECT committed_bytes FROM stash_instance_usage),(SELECT reserved_bytes FROM stash_instance_usage)",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(kept, (1, 2, 1, 2, None, 22, 23));
    let mut fresh = Connection::open_in_memory().unwrap();
    migrate(&mut fresh, "fresh").unwrap();
    assert_eq!(shape(&connection), shape(&fresh));
    assert!(shape(&fresh).iter().any(|item| item.0 == "table file_text"));
    // The upgraded database finds indexed text, and it goes with its file.
    connection
        .execute_batch(
            "INSERT INTO file_text(rowid,body) VALUES(7,'a quiet heron');
INSERT INTO file_text_state VALUES('file-one',7,'blob-new');",
        )
        .unwrap();
    let count = |sql: &str| {
        connection
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM file_text WHERE file_text MATCH 'heron'"),
        1
    );
    connection.execute("DELETE FROM files", []).unwrap();
    assert_eq!(count("SELECT committed_bytes FROM stash_instance_usage"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM file_versions"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM file_text"), 0);
    migrate(&mut connection, "legacy-snapshot").unwrap();
}

#[test]
fn rejected_v5_snapshot_rolls_back_the_whole_upgrade() {
    let mut connection = legacy_v5();
    assert!(matches!(
        migrate(&mut connection, "wrong"),
        Err(FileStashStoreError::BackupMismatch)
    ));
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        5
    );
    for missing in [
        "SELECT replaces FROM pending_uploads",
        "SELECT saved_by FROM file_versions",
        "SELECT content_saved_at FROM files",
        "SELECT 1 FROM file_text",
    ] {
        assert!(connection.prepare(missing).is_err(), "{missing}");
    }
    assert!(
        connection
            .execute("UPDATE stash_metadata SET schema_version=6", [])
            .is_err()
    );
    migrate(&mut connection, "legacy-snapshot").unwrap();
}

#[test]
fn a_damaged_v5_fingerprint_is_rejected_without_upgrading() {
    let mut connection = legacy_v5();
    connection
        .execute("UPDATE stash_metadata SET schema_fingerprint='invalid'", [])
        .unwrap();
    assert!(matches!(
        migrate(&mut connection, "legacy-snapshot"),
        Err(FileStashStoreError::Corrupt)
    ));
    assert!(connection.prepare("SELECT 1 FROM file_text").is_err());
}
