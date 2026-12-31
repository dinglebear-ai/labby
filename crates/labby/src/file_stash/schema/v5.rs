//! Upgrading a database that a release before saved artifacts wrote.

use super::*;

fn legacy_v4() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    // What v5 added is only in its own step.
    connection.execute_batch(SCHEMA).unwrap();
    connection.execute_batch("INSERT INTO stash_metadata VALUES(1,4,'labby-file-stash-v4-expiry-links','legacy-snapshot',1234);
INSERT INTO files VALUES('file-one','owner-one','notes.md','repo/notes.md',17,'file-one',1,1,1,'repo','text/markdown',9999999999,'triage (codex)');
INSERT INTO grants VALUES('grant-one','file-one','friend','active',1,NULL);
INSERT INTO links VALUES('link-one','download','owner-one','file-one','','',NULL,NULL,NULL,9999999999,1,NULL);
PRAGMA application_id=1279677233; PRAGMA user_version=4;").unwrap();
    connection
}

#[test]
fn v4_migration_keeps_files_on_for_agents_and_counts_as_they_were() {
    let mut connection = legacy_v4();
    assert!(matches!(
        migrate(&mut connection, "wrong"),
        Err(FileStashStoreError::BackupMismatch)
    ));
    assert!(
        connection
            .prepare("SELECT agent_access FROM files")
            .is_err()
    );
    migrate(&mut connection, "legacy-snapshot").unwrap();
    let kept: (String, i64, i64, String, i64, i64, i64) = connection
        .query_row(
            "SELECT folder,agent_access,expires_at,saved_by,(SELECT COUNT(*) FROM grants),(SELECT COUNT(*) FROM links),(SELECT committed_bytes FROM stash_instance_usage) FROM files",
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
    assert_eq!(
        kept,
        (
            "repo".into(),
            1,
            9_999_999_999,
            "triage (codex)".into(),
            1,
            1,
            17
        )
    );
    migrate(&mut connection, "legacy-snapshot").unwrap();
}

#[test]
fn a_v4_database_with_another_fingerprint_is_refused() {
    let mut connection = legacy_v4();
    connection
        .execute_batch("UPDATE stash_metadata SET schema_fingerprint='something-else'")
        .unwrap();
    assert!(matches!(
        migrate(&mut connection, "legacy-snapshot"),
        Err(FileStashStoreError::Corrupt)
    ));
}
