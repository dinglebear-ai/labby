//! Upgrading a database that a release before public links wrote.

use super::*;

fn legacy_v6() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    for step in [SCHEMA, MIGRATE_V4_TO_V5, MIGRATE_V5_TO_V6] {
        connection.execute_batch(step).unwrap();
    }
    connection.execute_batch("INSERT INTO stash_metadata VALUES(1,6,'labby-file-stash-v6-replace-text','legacy-snapshot',1234);
INSERT INTO files(file_id,owner_principal_id,display_name,collision_key,size_bytes,blob_key,ready,created_at,updated_at) VALUES('file-one','owner-one','a.png','a.png',17,'blob-one',1,1,1);
INSERT INTO links VALUES('hash-one','download','owner-one','file-one','','',NULL,NULL,NULL,9999999999,1,NULL);
PRAGMA application_id=1279677233; PRAGMA user_version=6;").unwrap();
    connection
        .pragma_update(None, "foreign_keys", true)
        .unwrap();
    connection
}

#[test]
fn v6_migration_keeps_files_and_makes_nothing_public() {
    let mut connection = legacy_v6();
    assert!(matches!(
        migrate(&mut connection, "wrong"),
        Err(FileStashStoreError::BackupMismatch)
    ));
    assert!(connection.prepare("SELECT 1 FROM public_links").is_err());
    migrate(&mut connection, "legacy-snapshot").unwrap();
    let count = |table: &str| {
        connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(
        (count("files"), count("links"), count("public_links")),
        (1, 1, 0)
    );
    connection
        .execute_batch("INSERT INTO public_links(link_id,slug,file_id,owner_principal_id,created_at) VALUES('one','plan','file-one','owner-one',1); DELETE FROM files;")
        .unwrap();
    assert_eq!(count("public_links"), 0, "a link goes with its file");
}
