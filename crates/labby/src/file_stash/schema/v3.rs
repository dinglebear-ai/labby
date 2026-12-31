//! Upgrading a database that a release before one-time links wrote.

use super::*;

/// The current schema without what v4 added.
pub(super) fn schema_v3() -> String {
    SCHEMA
        .replace(",retain_seconds INTEGER CHECK(retain_seconds>0),saved_by TEXT) STRICT;\nCREATE UNIQUE INDEX stash_pending", ") STRICT;\nCREATE UNIQUE INDEX stash_pending")
        .replace(",expires_at INTEGER,saved_by TEXT) STRICT;", ") STRICT;")
        .replace("IN(1,2,3,4)", "IN(1,2,3)")
        .lines()
        .filter(|line| !line.contains("links(") && !line.contains("stash_files_expiry"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn legacy_v3() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(&schema_v3()).unwrap();
    connection.execute_batch("INSERT INTO stash_metadata VALUES(1,3,'labby-file-stash-v3-context-folders','legacy-snapshot',1234);
INSERT INTO files VALUES('file-one','owner-one','notes.md','work/notes.md',17,'blob-one',1,1,1,'work','text/markdown');
INSERT INTO grants VALUES('grant-one','file-one','other-one','active',1,NULL);
INSERT INTO pending_uploads VALUES('upload-one','owner-one','draft.md','draft.md',23,'pending',9999999999,1,1,'','text/markdown');
PRAGMA application_id=1279677233; PRAGMA user_version=3;").unwrap();
    connection
}

#[test]
fn v3_migration_keeps_every_file_without_an_expiry_and_matches_a_new_database() {
    let mut connection = legacy_v3();
    connection
        .pragma_update(None, "foreign_keys", true)
        .unwrap();
    migrate(&mut connection, "legacy-snapshot").unwrap();
    let kept: (String, Option<i64>, i64, Option<i64>) = connection
        .query_row(
            "SELECT f.folder,f.expires_at,(SELECT COUNT(*) FROM grants),(SELECT retain_seconds FROM pending_uploads) FROM files f",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(kept, ("work".into(), None, 1, None));
    let mut fresh = Connection::open_in_memory().unwrap();
    migrate(&mut fresh, "fresh").unwrap();
    let columns = |connection: &Connection| {
        ["files", "pending_uploads", "links"].map(|table| {
            connection
                .prepare(&format!("PRAGMA table_info({table})"))
                .unwrap()
                .query_map([], |row| {
                    Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        })
    };
    assert_eq!(columns(&connection), columns(&fresh));
    migrate(&mut connection, "legacy-snapshot").unwrap();
}

#[test]
fn rejected_v3_snapshot_rolls_back_the_whole_upgrade() {
    let mut connection = legacy_v3();
    assert!(matches!(
        migrate(&mut connection, "wrong"),
        Err(FileStashStoreError::BackupMismatch)
    ));
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        3
    );
    assert!(connection.prepare("SELECT expires_at FROM files").is_err());
    assert!(connection.prepare("SELECT kind FROM links").is_err());
    migrate(&mut connection, "legacy-snapshot").unwrap();
}
