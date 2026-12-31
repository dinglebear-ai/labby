use super::*;

#[test]
fn v3_migration_keeps_files_on_for_agents_and_counts_as_they_were() {
    let mut connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection.execute_batch("INSERT INTO stash_metadata VALUES(1,3,'labby-file-stash-v3-context-folders','legacy-snapshot',1234);
INSERT INTO files VALUES('file-one','owner-one','notes.md','repo/notes.md',17,'file-one',1,1,1,'repo','text/markdown');
INSERT INTO grants VALUES('grant-one','file-one','friend','active',1,NULL);
PRAGMA application_id=1279677233; PRAGMA user_version=3;").unwrap();
    assert!(migrate(&mut connection, "wrong").is_err());
    migrate(&mut connection, "legacy-snapshot").unwrap();
    let kept: (String, i64, i64, i64) = connection
            .query_row(
                "SELECT folder,agent_access,(SELECT COUNT(*) FROM grants),(SELECT committed_bytes FROM stash_instance_usage) FROM files",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
    assert_eq!(kept, ("repo".into(), 1, 1, 17));
    migrate(&mut connection, "legacy-snapshot").unwrap();
}
