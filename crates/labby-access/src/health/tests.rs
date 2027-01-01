#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

use super::*;

#[test]
fn legacy_validation_operational_errors_are_not_reported_as_corruption() {
    assert_eq!(
        classify_access_store_error(&super::super::error::AccessStoreError::Locked),
        AccessHealth::new(AccessHealthStatus::Locked, "retry_access_store_check")
    );
    assert_eq!(
        classify_access_store_error(&super::super::error::AccessStoreError::ReadOnly),
        AccessHealth::new(AccessHealthStatus::ReadOnly, "make_access_store_writable")
    );
    assert_eq!(
        classify_access_store_error(&super::super::error::AccessStoreError::Unavailable(
            "temporary".to_string()
        )),
        AccessHealth::new(AccessHealthStatus::Unavailable, "check_access_store")
    );
}

#[test]
fn superseded_v8_store_is_routed_to_migration_rather_than_reported_corrupt() {
    use super::super::migrations;

    let connection = migrations::canonical_legacy_v8_schema().unwrap();
    connection
        .execute(
            "INSERT INTO access_metadata VALUES(1,8,?1,4,100,0,NULL)",
            [migrations::V8_LEGACY_SCHEMA_FINGERPRINT],
        )
        .unwrap();
    connection
        .pragma_update(None, "application_id", migrations::APPLICATION_ID)
        .unwrap();
    connection
        .pragma_update(None, "user_version", migrations::V8_SCHEMA_VERSION)
        .unwrap();

    // The store is a v8 store with intact rows in the superseded v8 shape. Reporting corruption here would send an operator
    // after data loss and strand the store with no upgrade path.
    assert_eq!(
        inspect_connection(&connection),
        AccessHealth::new(
            AccessHealthStatus::MigrationRequired {
                found: migrations::V8_SCHEMA_VERSION
            },
            "migrate_access_store",
        )
    );
}

#[test]
fn legacy_v8_fingerprint_without_exact_legacy_shape_is_corrupt() {
    use super::super::migrations;

    let connection = migrations::canonical_v8_schema().unwrap();
    connection
        .execute(
            "INSERT INTO access_metadata VALUES(1,8,?1,4,100,0,NULL)",
            [migrations::V8_LEGACY_SCHEMA_FINGERPRINT],
        )
        .unwrap();
    connection
        .pragma_update(None, "application_id", migrations::APPLICATION_ID)
        .unwrap();
    connection
        .pragma_update(None, "user_version", migrations::V8_SCHEMA_VERSION)
        .unwrap();

    assert_eq!(
        inspect_connection(&connection),
        AccessHealth::new(AccessHealthStatus::Corrupt, "repair_access_store")
    );
}

#[test]
fn unknown_current_v8_fingerprint_is_corrupt() {
    use super::super::migrations;

    let connection = migrations::canonical_v8_schema().unwrap();
    connection
        .execute(
            "INSERT INTO access_metadata VALUES(1,8,'labby-access-v8-unknown',4,100,0,NULL)",
            [],
        )
        .unwrap();
    connection
        .pragma_update(None, "application_id", migrations::APPLICATION_ID)
        .unwrap();
    connection
        .pragma_update(None, "user_version", migrations::V8_SCHEMA_VERSION)
        .unwrap();

    assert_eq!(
        inspect_connection(&connection),
        AccessHealth::new(AccessHealthStatus::Corrupt, "repair_access_store")
    );
}

#[tokio::test]
async fn bootstrapped_store_is_ready() {
    use labby_auth::{Authenticator, VerifiedIdentity};

    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    let store = super::super::store::AccessStore::open(path.clone())
        .await
        .unwrap();
    let input = super::super::bootstrap::BootstrapOwnerInput::new(
        VerifiedIdentity::local_credential(
            Authenticator::StaticBearer,
            "static-bearer:health-test",
        )
        .unwrap(),
        "Local",
        "Default",
    )
    .unwrap();
    store.bootstrap_owner(input).await.unwrap();
    drop(store);

    assert_eq!(
        inspect_health(&path),
        AccessHealth::new(AccessHealthStatus::Ready, "ready")
    );
}

fn secure_path(directory: &tempfile::TempDir) -> PathBuf {
    #[cfg(unix)]
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    directory.path().join("access.db")
}

#[test]
fn missing_store_is_observational() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);

    assert_eq!(
        inspect_health(&path),
        AccessHealth::new(AccessHealthStatus::Missing, "initialize_access_store")
    );
    assert!(!path.exists());
    assert!(!sidecar_path(&path, "-wal").exists());
    assert!(!sidecar_path(&path, "-shm").exists());
    assert!(!sidecar_path(&path, "-journal").exists());
}

#[tokio::test]
async fn current_schema_inspection_is_exactly_observational() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    let store = super::super::store::AccessStore::open(path.clone())
        .await
        .unwrap();
    drop(store);
    assert!(!sidecar_path(&path, "-wal").exists());
    assert!(!sidecar_path(&path, "-shm").exists());

    let before_bytes = std::fs::read(&path).unwrap();
    let before_metadata = std::fs::metadata(&path).unwrap();
    let mut before_entries = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    before_entries.sort();

    assert_eq!(
        inspect_health(&path),
        AccessHealth::new(
            AccessHealthStatus::Uninitialized,
            "bootstrap_access_store_owner"
        )
    );

    let after_metadata = std::fs::metadata(&path).unwrap();
    let mut after_entries = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    after_entries.sort();
    assert_eq!(after_entries, before_entries);
    assert_eq!(std::fs::read(&path).unwrap(), before_bytes);
    assert_eq!(after_metadata.len(), before_metadata.len());
    assert_eq!(
        after_metadata.modified().unwrap(),
        before_metadata.modified().unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        assert_eq!(after_metadata.dev(), before_metadata.dev());
        assert_eq!(after_metadata.ino(), before_metadata.ino());
        assert_eq!(after_metadata.mode(), before_metadata.mode());
    }
    assert!(!sidecar_path(&path, "-wal").exists());
    assert!(!sidecar_path(&path, "-shm").exists());
    assert!(!sidecar_path(&path, "-journal").exists());
}

#[test]
fn v1_store_is_not_migrated_or_mutated() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(super::super::migrations::V1_METADATA_SCHEMA)
        .unwrap();
    connection
        .execute_batch(super::super::migrations::DOMAIN_SCHEMA)
        .unwrap();
    connection
        .execute(
            "INSERT INTO access_metadata VALUES (1, ?1, ?2, 7, unixepoch())",
            rusqlite::params![
                super::super::migrations::V1_SCHEMA_VERSION,
                super::super::migrations::V1_SCHEMA_FINGERPRINT
            ],
        )
        .unwrap();
    connection
        .pragma_update(
            None,
            "application_id",
            super::super::migrations::APPLICATION_ID,
        )
        .unwrap();
    connection
        .pragma_update(
            None,
            "user_version",
            super::super::migrations::V1_SCHEMA_VERSION,
        )
        .unwrap();
    drop(connection);
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let before = std::fs::read(&path).unwrap();

    assert_eq!(
        inspect_health(&path),
        AccessHealth::new(
            AccessHealthStatus::MigrationRequired {
                found: super::super::migrations::V1_SCHEMA_VERSION
            },
            "migrate_access_store"
        )
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let connection = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        super::super::migrations::V1_SCHEMA_VERSION
    );
}

#[test]
fn canonical_v2_store_is_migratable_not_corrupt_and_is_not_mutated() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(super::super::migrations::V2_METADATA_SCHEMA)
        .unwrap();
    connection
        .execute_batch(super::super::migrations::DOMAIN_SCHEMA)
        .unwrap();
    connection
        .execute(
            "INSERT INTO access_metadata VALUES (1, ?1, ?2, 0, unixepoch(), 0, NULL)",
            rusqlite::params![
                super::super::migrations::V2_SCHEMA_VERSION,
                super::super::migrations::V2_SCHEMA_FINGERPRINT
            ],
        )
        .unwrap();
    connection
        .pragma_update(
            None,
            "application_id",
            super::super::migrations::APPLICATION_ID,
        )
        .unwrap();
    connection
        .pragma_update(
            None,
            "user_version",
            super::super::migrations::V2_SCHEMA_VERSION,
        )
        .unwrap();
    drop(connection);
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let before = std::fs::read(&path).unwrap();

    assert_eq!(
        inspect_health(&path),
        AccessHealth::new(
            AccessHealthStatus::MigrationRequired {
                found: super::super::migrations::V2_SCHEMA_VERSION
            },
            "migrate_access_store"
        )
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn malformed_v2_store_is_corrupt_not_migratable() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    let connection = Connection::open(&path).unwrap();
    connection
        .pragma_update(
            None,
            "user_version",
            super::super::migrations::V2_SCHEMA_VERSION,
        )
        .unwrap();
    drop(connection);
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

    assert_eq!(
        inspect_health(&path),
        AccessHealth::new(AccessHealthStatus::Corrupt, "repair_access_store")
    );
}

#[test]
fn canonical_v3_and_v4_stores_are_migratable_without_mutation() {
    for version in [
        super::super::migrations::V3_SCHEMA_VERSION,
        super::super::migrations::V4_SCHEMA_VERSION,
    ] {
        let connection = populated_legacy_schema(version);
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_path(&directory);
        connection
            .execute("VACUUM INTO ?1", [path.to_string_lossy().as_ref()])
            .unwrap();
        drop(connection);
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let before = std::fs::read(&path).unwrap();

        assert_eq!(
            inspect_health(&path),
            AccessHealth::new(
                AccessHealthStatus::MigrationRequired { found: version },
                "migrate_access_store"
            ),
            "schema v{version}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "schema v{version}");
    }
}

#[test]
fn malformed_v3_and_v4_stores_are_corrupt_not_migratable() {
    for version in [
        super::super::migrations::V3_SCHEMA_VERSION,
        super::super::migrations::V4_SCHEMA_VERSION,
    ] {
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_path(&directory);
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "user_version", version)
            .unwrap();
        drop(connection);
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

        assert_eq!(
            inspect_health(&path),
            AccessHealth::new(AccessHealthStatus::Corrupt, "repair_access_store"),
            "schema v{version}"
        );
    }

    for version in [
        super::super::migrations::V3_SCHEMA_VERSION,
        super::super::migrations::V4_SCHEMA_VERSION,
    ] {
        let connection = populated_legacy_schema(version);
        connection
                .execute(
                    "UPDATE access_metadata SET bootstrap_generation=1, bootstrap_identity_fingerprint='missing-bootstrap-state' WHERE singleton=1",
                    [],
                )
                .unwrap();
        let directory = super::super::test_support::secure_tempdir();
        let path = secure_path(&directory);
        connection
            .execute("VACUUM INTO ?1", [path.to_string_lossy().as_ref()])
            .unwrap();
        drop(connection);
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            inspect_health(&path),
            AccessHealth::new(AccessHealthStatus::Corrupt, "repair_access_store")
        );
    }
}

fn populated_legacy_schema(version: i64) -> Connection {
    let (connection, fingerprint) = match version {
        super::super::migrations::V3_SCHEMA_VERSION => (
            super::super::migrations::canonical_v3_schema().unwrap(),
            super::super::migrations::V3_SCHEMA_FINGERPRINT,
        ),
        super::super::migrations::V4_SCHEMA_VERSION => (
            super::super::migrations::canonical_v4_schema().unwrap(),
            super::super::migrations::V4_SCHEMA_FINGERPRINT,
        ),
        _ => unreachable!("test uses only canonical legacy schemas"),
    };
    connection
        .execute(
            "INSERT INTO access_metadata VALUES(1,?1,?2,7,123,0,NULL)",
            rusqlite::params![version, fingerprint],
        )
        .unwrap();
    connection
        .pragma_update(
            None,
            "application_id",
            super::super::migrations::APPLICATION_ID,
        )
        .unwrap();
    connection
        .pragma_update(None, "user_version", version)
        .unwrap();
    connection
}

#[test]
fn newer_schema_is_distinct_and_unchanged() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    let connection = Connection::open(&path).unwrap();
    connection.pragma_update(None, "user_version", 999).unwrap();
    drop(connection);
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

    assert_eq!(
        inspect_health(&path),
        AccessHealth::new(AccessHealthStatus::NewerSchema, "upgrade_labby")
    );
}

#[test]
fn malformed_v1_store_is_corrupt_not_uninitialized() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    let connection = Connection::open(&path).unwrap();
    connection
        .pragma_update(
            None,
            "user_version",
            super::super::migrations::V1_SCHEMA_VERSION,
        )
        .unwrap();
    drop(connection);
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

    assert_eq!(
        inspect_health(&path),
        AccessHealth::new(AccessHealthStatus::Corrupt, "repair_access_store")
    );
}

#[test]
fn existing_sidecar_prevents_opening_store() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    std::fs::write(&path, b"not opened").unwrap();
    let wal = sidecar_path(&path, "-wal");
    std::fs::write(&wal, b"present").unwrap();
    #[cfg(unix)]
    {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(&wal, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    assert_eq!(
        inspect_health(&path),
        AccessHealth::new(AccessHealthStatus::Locked, "retry_access_store_check")
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"not opened");
}

#[test]
fn live_rollback_journal_transaction_is_refused_without_mutation() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    let mut writer = Connection::open(&path).unwrap();
    writer
        .execute_batch(
            "CREATE TABLE live_write(value INTEGER NOT NULL); INSERT INTO live_write VALUES (1);",
        )
        .unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let transaction = writer.transaction().unwrap();
    transaction
        .execute("UPDATE live_write SET value = 2", [])
        .unwrap();
    let journal = sidecar_path(&path, "-journal");
    assert!(journal.exists());

    let database_before = std::fs::read(&path).unwrap();
    let journal_before = std::fs::read(&journal).unwrap();
    let database_snapshot = file_snapshot(&std::fs::metadata(&path).unwrap());
    let journal_snapshot = file_snapshot(&std::fs::metadata(&journal).unwrap());

    assert_eq!(
        inspect_health(&path),
        AccessHealth::new(AccessHealthStatus::Locked, "retry_access_store_check")
    );
    assert_eq!(std::fs::read(&path).unwrap(), database_before);
    assert_eq!(std::fs::read(&journal).unwrap(), journal_before);
    assert_eq!(
        file_snapshot(&std::fs::metadata(&path).unwrap()),
        database_snapshot
    );
    assert_eq!(
        file_snapshot(&std::fs::metadata(&journal).unwrap()),
        journal_snapshot
    );

    transaction.rollback().unwrap();
}

#[tokio::test]
async fn live_wal_store_is_inspected_without_sidecar_mutation() {
    use labby_auth::{Authenticator, VerifiedIdentity};

    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    let store = super::super::store::AccessStore::open(path.clone())
        .await
        .unwrap();
    store
        .bootstrap_owner(
            super::super::bootstrap::BootstrapOwnerInput::new(
                VerifiedIdentity::local_credential(
                    Authenticator::StaticBearer,
                    "static-bearer:live-health-test",
                )
                .unwrap(),
                "Local",
                "Default",
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let wal = sidecar_path(&path, "-wal");
    let shm = sidecar_path(&path, "-shm");
    assert!(wal.exists());
    assert!(shm.exists());
    let mut entries_before = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    entries_before.sort();
    let before = [&path, &wal, &shm].map(|file| {
        (
            std::fs::read(file).unwrap(),
            file_snapshot(&std::fs::metadata(file).unwrap()),
        )
    });

    assert_eq!(
        inspect_health(&path),
        AccessHealth::new(AccessHealthStatus::Ready, "ready")
    );
    for (file, (expected_bytes, expected_snapshot)) in [&path, &wal, &shm].into_iter().zip(before) {
        let actual_snapshot = file_snapshot(&std::fs::metadata(file).unwrap());
        if file == &shm {
            assert!(actual_snapshot.same_coordination_file(expected_snapshot));
            continue;
        }
        assert_eq!(std::fs::read(file).unwrap(), expected_bytes);
        if file == &wal {
            assert!(actual_snapshot.same_write_ahead_log(expected_snapshot));
        } else {
            assert_eq!(actual_snapshot, expected_snapshot);
        }
    }
    let mut entries_after = std::fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    entries_after.sort();
    assert_eq!(entries_after, entries_before);
    assert!(!sidecar_path(&path, "-journal").exists());
    drop(store);
}

/// SQLite as root re-applies the WAL's owner on every open. Do the same
/// here directly, so the case is covered when the tests are not root.
#[test]
#[cfg(unix)]
fn reapplied_wal_owner_is_not_a_concurrent_change() {
    use std::io::Write as _;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    let wal = sidecar_path(&path, "-wal");
    std::fs::write(&wal, b"wal").unwrap();
    std::fs::set_permissions(&wal, std::fs::Permissions::from_mode(0o600)).unwrap();
    let captured = capture_sidecars(&path).unwrap();
    let before = std::fs::metadata(&wal).unwrap();

    // Kernel timestamps are coarse; wait until the change is observable.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        std::os::unix::fs::chown(&wal, Some(before.uid()), Some(before.gid())).unwrap();
        let after = std::fs::metadata(&wal).unwrap();
        if (after.ctime(), after.ctime_nsec()) != (before.ctime(), before.ctime_nsec()) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "ctime never moved");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(same_sidecars(&path, &captured));

    std::fs::OpenOptions::new()
        .append(true)
        .open(&wal)
        .unwrap()
        .write_all(b"frame")
        .unwrap();
    assert!(!same_sidecars(&path, &captured));
}

#[test]
#[cfg(unix)]
fn symlink_is_insecure_and_target_is_not_opened() {
    let directory = super::super::test_support::secure_tempdir();
    let path = secure_path(&directory);
    let target = directory.path().join("target.db");
    std::fs::write(&target, b"not sqlite").unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();

    assert_eq!(inspect_health(&path).status, AccessHealthStatus::Insecure);
    assert_eq!(std::fs::read(target).unwrap(), b"not sqlite");
}
