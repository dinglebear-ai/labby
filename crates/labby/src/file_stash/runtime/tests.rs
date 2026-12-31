use super::*;

#[test]
fn janitor_failure_delay_never_drops_below_the_normal_interval() {
    let interval = std::time::Duration::from_mins(1);
    assert_eq!(
        next_janitor_delay(interval, interval, std::time::Duration::from_secs(1)),
        interval
    );
    assert_eq!(
        next_janitor_delay(interval, interval, std::time::Duration::from_mins(5)),
        std::time::Duration::from_mins(2)
    );
}
#[cfg(target_os = "linux")]
fn root(temp: &tempfile::TempDir, name: &str) -> PathBuf {
    std::fs::canonicalize(temp.path()).unwrap().join(name)
}
#[tokio::test]
#[cfg(target_os = "linux")]
async fn initializes_restarts_checkpoints_and_detects_mismatch() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let runtime = FileStashRuntime::initialize(root.clone()).await;
    assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
    runtime.shutdown().await;
    assert_eq!(runtime.status().await, FileStashStatus::Shutdown);
    assert_eq!(
        FileStashRuntime::initialize(root.clone())
            .await
            .wait_for_recovery()
            .await,
        FileStashStatus::Ready
    );
    std::fs::write(root.join("snapshot-id"), "01J00000000000000000000000").unwrap();
    assert_eq!(
        FileStashRuntime::initialize(root).await.status().await,
        FileStashStatus::Blocked(FileStashBlockedReason::BackupMismatch)
    );
}
/// Store one file and stop, leaving a populated root behind.
#[cfg(target_os = "linux")]
async fn populated(root: &Path) -> String {
    let runtime = FileStashRuntime::initialize(root.to_path_buf()).await;
    let id = store_file(&runtime, "a.txt").await;
    runtime.shutdown().await;
    id
}

#[cfg(target_os = "linux")]
async fn store_file(runtime: &FileStashRuntime, name: &str) -> String {
    let blobs = runtime.blob_store().await.unwrap();
    let owner = super::super::PrincipalId::for_test("owner");
    let (reservation, admission) = blobs
        .reserve(&owner, name.into(), name.into(), 4)
        .await
        .unwrap();
    blobs
        .write_reserved(
            reservation,
            admission,
            &b"kept"[..],
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap()
}

#[cfg(target_os = "linux")]
fn private(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Settle a start whose hygiene passes run every second, and give the first
/// pass time to finish.
#[cfg(target_os = "linux")]
async fn settled(root: &Path) -> (FileStashRuntime, FileStashStatus) {
    let runtime = FileStashRuntime::initialize_with_interval(
        root.to_path_buf(),
        std::time::Duration::from_secs(1),
    )
    .await;
    let status = runtime.wait_for_recovery().await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    (runtime, status)
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn stored_blobs_survive_missing_or_empty_metadata() {
    for case in [
        "missing",
        "zero-length",
        "blank",
        "uninitialized",
        "missing-and-unmarked",
    ] {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let id = populated(&root).await;
        let metadata = root.join("metadata.sqlite3");
        let marker = std::fs::read(root.join("snapshot-id")).unwrap();
        let backup = std::fs::read(&metadata).unwrap();
        std::fs::remove_file(&metadata).unwrap();
        match case {
            "missing" => {}
            "missing-and-unmarked" => {
                std::fs::remove_file(root.join("snapshot-id")).unwrap();
            }
            "zero-length" => {
                std::fs::write(&metadata, b"").unwrap();
                private(&metadata);
            }
            "blank" => {
                std::fs::write(&metadata, vec![0; backup.len()]).unwrap();
                private(&metadata);
            }
            _ => {
                // A database whose first migration never reached the main
                // file: valid SQLite, no schema.
                let connection = rusqlite::Connection::open(&metadata).unwrap();
                connection
                    .execute_batch("CREATE TABLE t(x); DROP TABLE t;")
                    .unwrap();
                drop(connection);
                private(&metadata);
                assert!(std::fs::metadata(&metadata).unwrap().len() > 0);
            }
        }
        let wal = root.join("metadata.sqlite3-wal");
        std::fs::write(&wal, b"leftover").unwrap();
        private(&wal);

        let (runtime, status) = settled(&root).await;
        assert_eq!(
            std::fs::read(root.join("blobs").join(&id)).ok().as_deref(),
            Some(&b"kept"[..]),
            "{case}: the stored blob must survive"
        );
        assert!(
            matches!(
                status,
                FileStashStatus::Blocked(
                    FileStashBlockedReason::MetadataMissing | FileStashBlockedReason::Corrupt
                )
            ),
            "{case}: {status:?}"
        );
        assert_eq!(
            metadata.exists(),
            !case.starts_with("missing"),
            "{case}: a refused start must not create metadata"
        );
        if case.starts_with("missing") || case == "zero-length" {
            assert_eq!(
                status,
                FileStashStatus::Blocked(FileStashBlockedReason::MetadataMissing)
            );
            assert_eq!(
                std::fs::read(&wal).ok().as_deref(),
                Some(&b"leftover"[..]),
                "{case}: a refused start must not touch the WAL"
            );
        }
        assert_eq!(
            root.join("snapshot-id").exists(),
            case != "missing-and-unmarked",
            "{case}: a refused start must not create a marker"
        );
        runtime.shutdown().await;

        // Restoring the matching metadata brings the file back.
        let _missing = std::fs::remove_file(&wal);
        std::fs::write(&metadata, &backup).unwrap();
        private(&metadata);
        std::fs::write(root.join("snapshot-id"), &marker).unwrap();
        private(&root.join("snapshot-id"));
        let restored = FileStashRuntime::initialize(root.clone()).await;
        assert_eq!(
            restored.wait_for_recovery().await,
            FileStashStatus::Ready,
            "{case}"
        );
        restored
            .store()
            .await
            .unwrap()
            .authorized_file("owner".into(), id)
            .await
            .unwrap();
        restored.shutdown().await;
    }
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn an_unclean_stop_keeps_stored_files_with_or_without_the_wal() {
    let temp = tempfile::TempDir::new().unwrap();
    let live = root(&temp, "stash");
    let runtime = FileStashRuntime::initialize(live.clone()).await;
    let id = store_file(&runtime, "a.txt").await;
    for with_wal in [true, false] {
        // What a killed process leaves: nothing was checkpointed yet.
        let stopped = root(&temp, if with_wal { "with-wal" } else { "without-wal" });
        let copied = std::process::Command::new("cp")
            .arg("-a")
            .args([&live, &stopped])
            .status()
            .unwrap();
        assert!(copied.success());
        assert!(stopped.join("metadata.sqlite3-wal").exists());
        if !with_wal {
            std::fs::remove_file(stopped.join("metadata.sqlite3-wal")).unwrap();
            std::fs::remove_file(stopped.join("metadata.sqlite3-shm")).unwrap();
        }
        let (restarted, status) = settled(&stopped).await;
        if with_wal {
            assert_eq!(status, FileStashStatus::Ready);
        } else {
            assert_eq!(
                status,
                FileStashStatus::Blocked(FileStashBlockedReason::Corrupt)
            );
        }
        assert!(stopped.join("blobs").join(&id).exists(), "{with_wal}");
        restarted.shutdown().await;
    }
    runtime.shutdown().await;
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn metadata_that_lists_a_missing_blob_never_costs_an_unlisted_one() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let old = populated(&root).await;
    let metadata = root.join("metadata.sqlite3");
    let backup = std::fs::read(&metadata).unwrap();
    // After the backup one file is deleted and another one is stored.
    let runtime = FileStashRuntime::initialize(root.clone()).await;
    let deleted = runtime
        .store()
        .await
        .unwrap()
        .delete_file("owner".into(), old)
        .await
        .unwrap()
        .remove(0);
    runtime
        .blob_store()
        .await
        .unwrap()
        .remove_blob(&deleted)
        .unwrap();
    let new = store_file(&runtime, "b.txt").await;
    runtime.shutdown().await;
    std::fs::write(&metadata, &backup).unwrap();
    private(&metadata);

    let (restarted, status) = settled(&root).await;
    assert_eq!(status, FileStashStatus::Ready);
    tokio::time::sleep(std::time::Duration::from_millis(1_200)).await;
    assert!(root.join("blobs").join(&new).exists());
    restarted.shutdown().await;
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn an_interrupted_first_start_still_initializes_an_empty_stash() {
    // Every state a stop can leave between creating the files and finishing
    // the first migration.
    let blank = "\0".repeat(26);
    for (marker, migrating) in [
        (None, false),
        (Some(""), false),
        (Some("01J0000"), false),
        (Some(blank.as_str()), false),
        (None, true),
    ] {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let verified = prepare_root(&root).unwrap();
        prepare_database_files(&verified.handle).unwrap();
        let metadata = root.join("metadata.sqlite3");
        assert_eq!(std::fs::metadata(&metadata).unwrap().len(), 0);
        if migrating {
            read_or_create_marker(&verified.handle, true).unwrap();
            rusqlite::Connection::open(&metadata)
                .unwrap()
                .pragma_update(None, "journal_mode", "WAL")
                .unwrap();
            assert!(std::fs::metadata(&metadata).unwrap().len() > 0);
        } else if let Some(torn) = marker {
            std::fs::write(root.join("snapshot-id"), torn).unwrap();
            private(&root.join("snapshot-id"));
        }
        let (runtime, status) = settled(&root).await;
        assert_eq!(status, FileStashStatus::Ready, "{marker:?} {migrating}");
        runtime.shutdown().await;
        let (runtime, status) = settled(&root).await;
        assert_eq!(status, FileStashStatus::Ready, "{marker:?} {migrating}");
        runtime.shutdown().await;
    }
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn an_empty_stash_without_metadata_starts_again_under_the_same_marker() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    settled(&root).await.0.shutdown().await;
    let marker = std::fs::read(root.join("snapshot-id")).unwrap();
    std::fs::remove_file(root.join("metadata.sqlite3")).unwrap();
    std::fs::write(root.join("metadata.sqlite3-wal"), b"leftover").unwrap();
    private(&root.join("metadata.sqlite3-wal"));
    let (runtime, status) = settled(&root).await;
    assert_eq!(status, FileStashStatus::Ready);
    runtime.shutdown().await;
    assert_eq!(std::fs::read(root.join("snapshot-id")).unwrap(), marker);
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn an_unrecognized_blob_entry_prevents_starting_empty() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    drop(prepare_root(&root).unwrap());
    std::fs::write(root.join("blobs/moved-aside"), b"kept").unwrap();
    let (_runtime, status) = settled(&root).await;
    assert_eq!(
        status,
        FileStashStatus::Blocked(FileStashBlockedReason::MetadataMissing)
    );
    assert!(root.join("blobs/moved-aside").exists());
    assert!(!root.join("metadata.sqlite3").exists());
    assert!(!root.join("snapshot-id").exists());
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn metadata_without_its_marker_is_a_mismatch_and_gets_no_new_marker() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let id = populated(&root).await;
    let marker = root.join("snapshot-id");
    let original = std::fs::read(&marker).unwrap();
    std::fs::remove_file(&marker).unwrap();
    let (_blocked, status) = settled(&root).await;
    assert_eq!(
        status,
        FileStashStatus::Blocked(FileStashBlockedReason::BackupMismatch)
    );
    assert!(!marker.exists());
    // A damaged marker beside metadata is never replaced either.
    std::fs::write(&marker, b"").unwrap();
    private(&marker);
    let (_blocked, status) = settled(&root).await;
    assert_eq!(
        status,
        FileStashStatus::Blocked(FileStashBlockedReason::UnsafeRoot)
    );
    assert_eq!(std::fs::read(&marker).unwrap(), b"");
    std::fs::write(&marker, original).unwrap();
    let (runtime, status) = settled(&root).await;
    assert_eq!(status, FileStashStatus::Ready);
    assert!(root.join("blobs").join(&id).exists());
    runtime.shutdown().await;
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn a_populated_stash_from_an_older_schema_keeps_its_blobs() {
    const TO_V5: &str = "
DROP TRIGGER stash_text_state_delete; DROP TABLE file_text_state; DROP TABLE file_text;
ALTER TABLE file_versions DROP COLUMN file_expires_at; ALTER TABLE file_versions DROP COLUMN file_updated_at;
ALTER TABLE file_versions DROP COLUMN saved_by; ALTER TABLE files DROP COLUMN content_saved_at;
ALTER TABLE pending_uploads DROP COLUMN replaces;
UPDATE stash_metadata SET schema_version=5,schema_fingerprint='labby-file-stash-v5-artifacts';
PRAGMA user_version=5;";
    const TO_V4: &str = "
DROP TABLE file_versions; DROP TABLE pending_artifacts; DROP TABLE artifacts;
DROP TRIGGER stash_file_usage_resize; ALTER TABLE files DROP COLUMN agent_access;
UPDATE stash_metadata SET schema_version=4,schema_fingerprint='labby-file-stash-v4-expiry-links';
PRAGMA user_version=4;";
    const TO_V3: &str = "
DROP TABLE links; DROP INDEX stash_files_expiry; ALTER TABLE files DROP COLUMN expires_at;
ALTER TABLE pending_uploads DROP COLUMN retain_seconds;
ALTER TABLE pending_uploads DROP COLUMN saved_by;
ALTER TABLE files DROP COLUMN saved_by;
UPDATE stash_metadata SET schema_version=3,schema_fingerprint='labby-file-stash-v3-context-folders';
PRAGMA user_version=3;";
    const TO_V2: &str = "
ALTER TABLE files DROP COLUMN folder; ALTER TABLE files DROP COLUMN content_type;
ALTER TABLE pending_uploads DROP COLUMN folder; ALTER TABLE pending_uploads DROP COLUMN content_type;
UPDATE stash_metadata SET schema_version=2,schema_fingerprint='labby-file-stash-v2-20260906-quota-counters';
PRAGMA user_version=2;";
    const TO_V1: &str = "
DROP TRIGGER stash_pending_usage_insert; DROP TRIGGER stash_pending_usage_delete;
DROP TRIGGER stash_file_usage_insert; DROP TRIGGER stash_file_usage_delete;
DROP TABLE stash_usage; DROP TABLE stash_instance_usage; DROP TABLE stash_recovery;
UPDATE stash_metadata SET schema_version=1,schema_fingerprint='labby-file-stash-v1-20260905-service-3';
PRAGMA user_version=1;";
    for downgrade in [
        TO_V5.to_owned(),
        format!("{TO_V5}{TO_V4}"),
        format!("{TO_V5}{TO_V4}{TO_V3}"),
        format!("{TO_V5}{TO_V4}{TO_V3}{TO_V2}"),
        format!("{TO_V5}{TO_V4}{TO_V3}{TO_V2}{TO_V1}"),
    ] {
        let temp = tempfile::TempDir::new().unwrap();
        let root = root(&temp, "stash");
        let id = populated(&root).await;
        rusqlite::Connection::open(root.join("metadata.sqlite3"))
            .unwrap()
            .execute_batch(&downgrade)
            .unwrap();
        let (runtime, status) = settled(&root).await;
        assert_eq!(status, FileStashStatus::Ready);
        assert_eq!(
            std::fs::read(root.join("blobs").join(&id)).unwrap(),
            b"kept"
        );
        runtime
            .store()
            .await
            .unwrap()
            .authorized_file("owner".into(), id)
            .await
            .unwrap();
        runtime.shutdown().await;
    }
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn metadata_emptied_while_running_never_costs_a_blob() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let id = populated(&root).await;
    let runtime = FileStashRuntime::initialize(root.clone()).await;
    let blobs = runtime.blob_store().await.unwrap();
    runtime.stop_janitor_for_test().await;
    std::fs::OpenOptions::new()
        .write(true)
        .open(root.join("metadata.sqlite3"))
        .unwrap()
        .set_len(0)
        .unwrap();
    let _outcome = blobs
        .scrub_integrity(tokio_util::sync::CancellationToken::new())
        .await;
    assert!(root.join("blobs").join(&id).exists());
    runtime.shutdown().await;
    let (_restarted, status) = settled(&root).await;
    assert!(matches!(status, FileStashStatus::Blocked(_)), "{status:?}");
    assert!(root.join("blobs").join(&id).exists());
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn hygiene_still_runs_when_expired_upload_cleanup_fails() {
    use std::os::unix::fs::PermissionsExt as _;
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let runtime =
        FileStashRuntime::initialize_with_interval(root.clone(), std::time::Duration::from_secs(1))
            .await;
    let store = runtime.store().await.unwrap();
    let stuck = store
        .reserve_upload("owner".into(), "a".into(), "a".into(), 1, 0, 16, 32, 10)
        .await
        .unwrap();
    super::super::store::inject_cancel_failure(stuck.upload_id, u32::MAX);
    // Let the pass that follows readiness finish, so that only a janitor
    // tick can reclaim the orphan.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let orphan = root.join("blobs/01J00000000000000000000000");
    std::fs::write(&orphan, b"orphan").unwrap();
    std::fs::set_permissions(&orphan, std::fs::Permissions::from_mode(0o600)).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while orphan.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a failing cleanup pass must not stop hygiene");
    runtime.shutdown().await;
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn background_recovery_is_observable_and_fails_closed_until_complete() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let initial = FileStashRuntime::initialize(root.clone()).await;
    assert_eq!(initial.wait_for_recovery().await, FileStashStatus::Ready);
    initial.shutdown().await;
    std::fs::write(root.join("tmp/recovery.pause"), b"pause").unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(
        root.join("tmp/recovery.pause"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();

    let restarted = Arc::new(FileStashRuntime::initialize(root).await);
    assert_eq!(restarted.status().await, FileStashStatus::Recovering);
    use axum::{extract::State as AxumState, http::StatusCode, response::IntoResponse as _};
    let app_state =
        crate::api::state::AppState::new().with_file_stash_runtime(Arc::clone(&restarted));
    assert_eq!(
        crate::api::health::ready(AxumState(app_state.clone()))
            .await
            .into_response()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(matches!(
        &*restarted.state.lock().await,
        State::Recovering(_)
    ));
    // The production resolution never waits: while recovery is in
    // progress every caller is refused with Unavailable.
    assert!(matches!(
        restarted.store_without_waiting().await,
        Err(FileStashBlockedReason::Unavailable)
    ));

    super::super::blob::TEST_RECOVERY_RESUME.notify_one();
    assert_eq!(restarted.wait_for_recovery().await, FileStashStatus::Ready);
    assert!(restarted.store().await.is_ok());
    assert_eq!(
        crate::api::health::ready(AxumState(app_state.clone()))
            .await
            .into_response()
            .status(),
        StatusCode::OK
    );
    restarted.shutdown().await;
    assert_eq!(
        crate::api::health::ready(AxumState(app_state))
            .await
            .into_response()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn ready_precedes_bounded_orphan_hygiene_and_shutdown_cancels_future_passes() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let initial = FileStashRuntime::initialize(root.clone()).await;
    assert_eq!(initial.wait_for_recovery().await, FileStashStatus::Ready);
    initial.shutdown().await;

    let first_orphan = root.join("blobs/01J00000000000000000000000");
    std::fs::write(&first_orphan, b"orphan").unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&first_orphan, std::fs::Permissions::from_mode(0o600)).unwrap();
    let restarted =
        FileStashRuntime::initialize_with_interval(root.clone(), std::time::Duration::from_secs(1))
            .await;

    // Readiness is published by the recovery pass itself. Exhaustive
    // hygiene runs behind it, so the transition must not wait for a
    // janitor tick. Timing the transition proves that without racing the
    // scrub, which may legitimately finish before the next statement.
    let ready_at = std::time::Instant::now();
    assert_eq!(restarted.wait_for_recovery().await, FileStashStatus::Ready);
    assert!(
        ready_at.elapsed() < std::time::Duration::from_millis(500),
        "exhaustive orphan hygiene must not delay the Ready transition"
    );
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while first_orphan.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("bounded janitor cadence did not remove orphan");

    // `shutdown` cancels the token and joins the janitor before it
    // returns, so an orphan created afterwards can only survive if no
    // further hygiene pass runs.
    restarted.shutdown().await;
    assert_eq!(restarted.status().await, FileStashStatus::Shutdown);
    let cancelled_orphan = root.join("blobs/01J00000000000000000000001");
    std::fs::write(&cancelled_orphan, b"keep after shutdown").unwrap();
    std::fs::set_permissions(&cancelled_orphan, std::fs::Permissions::from_mode(0o600)).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
    assert!(
        cancelled_orphan.exists(),
        "shutdown must cancel later hygiene passes"
    );
}
#[tokio::test]
#[cfg(target_os = "linux")]
async fn schema_enforces_cross_table_names_and_grantee_separation() {
    let temp = tempfile::TempDir::new().unwrap();
    let runtime = FileStashRuntime::initialize(root(&temp, "stash")).await;
    let store = runtime.store().await.unwrap();
    store.with_connection(|connection| {
        connection.execute("INSERT INTO files(file_id,owner_principal_id,display_name,collision_key,size_bytes,blob_key,ready,created_at,updated_at) VALUES('a','owner','Name','name',0,'a',1,1,1)",[]).map_err(FileStashStoreError::sqlite)?;
        assert!(connection.execute("INSERT INTO pending_uploads(upload_id,owner_principal_id,display_name,collision_key,reserved_bytes,state,expires_at,created_at,updated_at) VALUES('u','owner','NAME','name',0,'pending',9,1,1)",[]).is_err());
        assert!(connection.execute("INSERT INTO grants VALUES('g','a','owner','active',1,NULL)",[]).is_err());
        connection.execute("INSERT INTO grants VALUES('g','a','other','active',1,NULL)",[]).map_err(FileStashStoreError::sqlite)?;
        assert!(connection.execute("UPDATE grants SET grantee_principal_id='owner' WHERE grant_id='g'",[]).is_err());
        let plan: String = connection.query_row(
            "EXPLAIN QUERY PLAN SELECT file_id FROM files WHERE owner_principal_id='owner' AND ready=1 ORDER BY created_at DESC,file_id DESC LIMIT 50",
            [],
            |row| row.get(3),
        ).map_err(FileStashStoreError::sqlite)?;
        assert!(plan.contains("stash_files_owner_list"), "unexpected plan: {plan}");
        Ok(())
    }).await.unwrap();
}
#[tokio::test]
#[cfg(target_os = "linux")]
async fn rejects_intermediate_symlink_and_insecure_existing_mode() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let temp = tempfile::TempDir::new().unwrap();
    let canonical = std::fs::canonicalize(temp.path()).unwrap();
    let target = canonical.join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
    let link = canonical.join("link");
    symlink(&target, &link).unwrap();
    assert_eq!(
        FileStashRuntime::initialize(link.join("stash"))
            .await
            .status()
            .await,
        FileStashStatus::Blocked(FileStashBlockedReason::UnsafeRoot)
    );
    let insecure = canonical.join("insecure");
    std::fs::create_dir(&insecure).unwrap();
    std::fs::set_permissions(&insecure, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        FileStashRuntime::initialize(insecure).await.status().await,
        FileStashStatus::Blocked(FileStashBlockedReason::Permission)
    );
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn database_symlink_substitution_is_rejected_before_target_mutation() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::TempDir::new().unwrap();
    let stash_root = root(&temp, "stash");
    let runtime = FileStashRuntime::initialize(stash_root.clone()).await;
    assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
    runtime.shutdown().await;
    std::fs::remove_file(stash_root.join("metadata.sqlite3")).unwrap();
    let target = temp.path().join("victim");
    std::fs::write(&target, b"must-not-change").unwrap();
    symlink(&target, stash_root.join("metadata.sqlite3")).unwrap();
    assert_eq!(
        FileStashRuntime::initialize(stash_root)
            .await
            .status()
            .await,
        FileStashStatus::Blocked(FileStashBlockedReason::UnsafeRoot)
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"must-not-change");
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn database_open_stays_bound_to_verified_root_after_path_replacement() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp = tempfile::TempDir::new().unwrap();
    let stash_root = root(&temp, "stash");
    let verified = prepare_root(&stash_root).unwrap();
    prepare_database_files(&verified.handle).unwrap();
    let marker = read_or_create_marker(&verified.handle, true).unwrap();

    let displaced = temp.path().join("verified-root");
    std::fs::rename(&stash_root, &displaced).unwrap();
    std::fs::create_dir(&stash_root).unwrap();
    std::fs::set_permissions(&stash_root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let victim = stash_root.join("metadata.sqlite3");
    std::fs::write(&victim, b"must-not-change").unwrap();
    std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o600)).unwrap();

    let database =
        anchored_child_path(&verified.handle, &verified.path, "metadata.sqlite3").unwrap();
    let store = FileStashStore::open(database, marker).await.unwrap();
    store.checkpoint().await.unwrap();
    store.close();

    assert_eq!(std::fs::read(&victim).unwrap(), b"must-not-change");
    assert!(!stash_root.join("metadata.sqlite3-wal").exists());
    assert!(!stash_root.join("metadata.sqlite3-shm").exists());
    assert!(displaced.join("metadata.sqlite3").metadata().unwrap().len() > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg(target_os = "linux")]
async fn database_queue_saturates_and_shutdown_closes_existing_handles() {
    let temp = tempfile::TempDir::new().unwrap();
    let runtime = FileStashRuntime::initialize(root(&temp, "stash")).await;
    let store = runtime.store().await.unwrap();
    let held = store.clone();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let entered = Arc::clone(&barrier);
    let task = tokio::spawn(async move {
        held.with_connection(move |_| {
            entered.wait();
            std::thread::sleep(std::time::Duration::from_millis(250));
            Ok(())
        })
        .await
    });
    barrier.wait();
    assert!(matches!(
        store.with_connection(|_| Ok(())).await,
        Err(FileStashStoreError::Busy)
    ));
    task.await.unwrap().unwrap();
    runtime.shutdown().await;
    assert!(matches!(
        store.with_connection(|_| Ok(())).await,
        Err(FileStashStoreError::Unavailable)
    ));
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn rejects_corrupt_schema_fingerprint() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let runtime = FileStashRuntime::initialize(root.clone()).await;
    runtime.shutdown().await;
    let connection = rusqlite::Connection::open(root.join("metadata.sqlite3")).unwrap();
    connection
        .execute(
            "UPDATE stash_metadata SET schema_fingerprint='tampered' WHERE singleton=1",
            [],
        )
        .unwrap();
    drop(connection);
    assert_eq!(
        FileStashRuntime::initialize(root).await.status().await,
        FileStashStatus::Blocked(FileStashBlockedReason::Corrupt)
    );
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn rejects_future_schema_without_partial_migration() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let runtime = FileStashRuntime::initialize(root.clone()).await;
    runtime.shutdown().await;
    let connection = rusqlite::Connection::open(root.join("metadata.sqlite3")).unwrap();
    let future = super::super::schema::SCHEMA_VERSION + 1;
    connection
        .pragma_update(None, "user_version", future)
        .unwrap();
    drop(connection);
    assert_eq!(
        FileStashRuntime::initialize(root.clone())
            .await
            .status()
            .await,
        FileStashStatus::Blocked(FileStashBlockedReason::NewerSchema)
    );
    let connection = rusqlite::Connection::open(root.join("metadata.sqlite3")).unwrap();
    assert_eq!(
        connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        future
    );
}

#[cfg(not(target_os = "linux"))]
#[tokio::test]
async fn unsupported_targets_fail_closed_without_descriptor_rooted_sqlite() {
    let temp = tempfile::TempDir::new().unwrap();
    let runtime = FileStashRuntime::initialize(temp.path().join("stash")).await;
    assert_eq!(
        runtime.status().await,
        FileStashStatus::Blocked(FileStashBlockedReason::UnsafeRoot)
    );
    assert!(!temp.path().join("stash").exists());
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn deferred_janitor_allows_local_recovery_and_holds_nonessential_hygiene() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let id = populated(&root).await;
    let orphan = root.join("blobs/01J00000000000000000000000");
    std::fs::write(&orphan, b"orphan").unwrap();
    private(&orphan);
    let runtime = FileStashRuntime::initialize_with_preferences_deferred(
        root.clone(),
        FileStashPreferences {
            janitor_interval_seconds: 1,
            ..FileStashPreferences::default()
        },
    )
    .await;
    assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
    assert!(runtime.store_without_waiting().await.is_ok());

    // The immediate scrub and at least one regular pass would have removed
    // this orphan under ordinary startup, but neither is admitted yet.
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    assert!(orphan.exists());
    assert!(root.join("blobs").join(&id).exists());

    runtime.start_janitor();
    runtime.start_janitor();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while orphan.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("admitted initial scrub removes the unreferenced fixture");
    assert!(root.join("blobs").join(&id).exists());
    runtime.shutdown().await;
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn shutdown_of_held_janitor_never_starts_hygiene_on_late_release() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let id = populated(&root).await;
    let orphan = root.join("blobs/01J00000000000000000000000");
    std::fs::write(&orphan, b"orphan").unwrap();
    private(&orphan);
    let runtime = FileStashRuntime::initialize_with_preferences_deferred(
        root.clone(),
        FileStashPreferences::default(),
    )
    .await;
    assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
    runtime.shutdown().await;
    assert_eq!(runtime.status().await, FileStashStatus::Shutdown);
    assert!(runtime.janitor_task.lock().await.is_none());
    runtime.start_janitor();
    assert!(runtime.janitor_task.lock().await.is_none());
    assert!(orphan.exists());
    assert!(root.join("blobs").join(&id).exists());
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn dropping_a_held_runtime_cancels_the_worker_without_admitting_hygiene() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = root(&temp, "stash");
    let id = populated(&root).await;
    let orphan = root.join("blobs/01J00000000000000000000000");
    std::fs::write(&orphan, b"orphan").unwrap();
    private(&orphan);
    let runtime = FileStashRuntime::initialize_with_preferences_deferred(
        root.clone(),
        FileStashPreferences::default(),
    )
    .await;
    assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);

    // Keep the join handle only in this fixture to observe worker exit. In
    // production the synchronous drop fallback only sends cancellation.
    let worker = runtime.janitor_task.lock().await.take().unwrap();
    let start = runtime.janitor_start.clone();
    let admission = runtime.janitor_admission.clone();
    let cancel = runtime.janitor_cancel.clone();
    drop(runtime);
    assert!(admission.is_closed());
    assert!(cancel.is_cancelled());
    // Simulate a release racing with or arriving after the owner drop.
    start.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), worker)
        .await
        .expect("parked worker must exit after owner drop")
        .expect("parked worker must not panic");
    assert!(orphan.exists());
    assert!(root.join("blobs").join(&id).exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stash_durable_observation_distinguishes_pending_recovery_and_upload() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = FileStashRuntime::initialize_with_preferences_deferred(
        root(&temp, "stash"),
        FileStashPreferences::default(),
    )
    .await;
    assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
    let store = runtime.store().await.unwrap();
    assert!(!store.has_pending_durable_work().await.unwrap());
    store.begin_recovery().await.unwrap();
    assert!(store.has_pending_durable_work().await.unwrap());
    store.complete_recovery().await.unwrap();
    let blobs = runtime.blob_store().await.unwrap();
    let owner = super::super::PrincipalId::for_test("owner");
    let (reservation, admission) = blobs
        .reserve(&owner, "a.txt".into(), "a.txt".into(), 4)
        .await
        .unwrap();
    assert!(store.has_pending_durable_work().await.unwrap());
    drop(admission);
    store.cancel_upload(reservation.upload_id).await.unwrap();
    assert!(!store.has_pending_durable_work().await.unwrap());
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stash_hygiene_database_lease_outlives_cancelled_waiter() {
    struct Lease;
    impl RuntimeDrainLease for Lease {}
    let temp = tempfile::tempdir().unwrap();
    let runtime = FileStashRuntime::initialize_with_preferences_deferred(
        root(&temp, "stash"),
        FileStashPreferences::default(),
    )
    .await;
    assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
    let store = runtime.store().await.unwrap();
    let lease = Arc::new(Lease);
    let weak = Arc::downgrade(&lease);
    let admitted = store.with_drain_lease(Some(lease));
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let waiter = tokio::spawn(async move {
        admitted
            .with_connection(move |_| {
                entered.send(()).unwrap();
                release_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                Ok(())
            })
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    assert!(weak.upgrade().is_some());
    release.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while weak.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stash_checkpoint_reports_busy_result_until_reader_releases() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = FileStashRuntime::initialize_with_preferences_deferred(
        root(&temp, "stash"),
        FileStashPreferences::default(),
    )
    .await;
    assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
    let store = runtime.store().await.unwrap();
    store.checkpoint().await.unwrap();
    store
        .with_connection(|c| {
            c.busy_timeout(std::time::Duration::ZERO)
                .map_err(FileStashStoreError::sqlite)
        })
        .await
        .unwrap();
    {
        let reader = rusqlite::Connection::open(store.path()).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        reader
            .query_row(
                "SELECT phase FROM stash_recovery WHERE singleton=1",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap();
        store.begin_recovery().await.unwrap();
        assert!(matches!(
            store.checkpoint().await,
            Err(FileStashStoreError::Busy)
        ));
        reader.execute_batch("ROLLBACK").unwrap();
    }
    store.complete_recovery().await.unwrap();
    store.checkpoint().await.unwrap();
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stash_admitted_service_settles_existing_upload_while_drain_refuses_new_work() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct Lease(Arc<AtomicUsize>);
    impl RuntimeDrainLease for Lease {}
    impl Drop for Lease {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    struct Source {
        open: AtomicBool,
        active: Arc<AtomicUsize>,
    }
    impl RuntimeDrainSource for Source {
        fn enter(&self) -> Option<Arc<dyn RuntimeDrainLease>> {
            if !self.open.load(Ordering::SeqCst) {
                return None;
            }
            self.active.fetch_add(1, Ordering::SeqCst);
            Some(Arc::new(Lease(self.active.clone())))
        }
        fn mark_accounted(&self) -> bool {
            false
        }
        fn mark_unknown(&self) {}
    }
    let temp = tempfile::TempDir::new().unwrap();
    let source = Arc::new(Source {
        open: AtomicBool::new(true),
        active: Arc::new(AtomicUsize::new(0)),
    });
    let runtime = Arc::new(
        FileStashRuntime::initialize_with_preferences_deferred_and_drain(
            root(&temp, "stash"),
            FileStashPreferences::default(),
            Some(source.clone()),
        )
        .await,
    );
    assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
    let service = crate::dispatch::file_stash::FileStashService::new(
        runtime.clone(),
        Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
        50,
        1024,
    );
    let owner = super::super::PrincipalId::for_test("owner");
    let admitted = service.admitted().unwrap();
    let (reservation, admission) = admitted.reserve_upload(&owner, "a.txt", 4).await.unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    source.open.store(false, Ordering::SeqCst);
    assert!(service.admitted().is_err());
    let id = admitted
        .finalize_upload(
            reservation,
            admission,
            &b"kept"[..],
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    let (_, opened) = admitted.open_download(&owner, &id, false).await.unwrap();
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    drop(admitted);
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    drop(opened);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(
        !runtime
            .store()
            .await
            .unwrap()
            .has_pending_durable_work()
            .await
            .unwrap()
    );
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stash_shutdown_receipt_waits_for_actual_local_worker_exit() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = Arc::new(
        FileStashRuntime::initialize_with_preferences_deferred(
            root(&temp, "stash"),
            FileStashPreferences::default(),
        )
        .await,
    );
    assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
    let admitted = runtime
        .store()
        .await
        .unwrap()
        .with_drain_lease(runtime.admit_work().unwrap());
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let waiter = tokio::spawn(async move {
        admitted
            .with_connection(move |_| {
                entered.send(()).unwrap();
                release_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                Ok(())
            })
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    let closing = runtime.clone();
    let mut shutdown = tokio::spawn(async move { closing.shutdown().await });
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            if runtime.admit_work().is_err() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(25), &mut shutdown)
            .await
            .is_err()
    );
    release.send(()).unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), shutdown)
            .await
            .unwrap()
            .unwrap()
    );
    assert!(runtime.admit_work().is_err());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stash_shutdown_receipt_refuses_durable_pending_upload() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = FileStashRuntime::initialize_with_preferences_deferred(
        root(&temp, "stash"),
        FileStashPreferences::default(),
    )
    .await;
    assert_eq!(runtime.wait_for_recovery().await, FileStashStatus::Ready);
    let owner = super::super::PrincipalId::for_test("owner");
    let blobs = runtime
        .blob_store()
        .await
        .unwrap()
        .with_drain_lease(runtime.admit_work().unwrap());
    let (_, admission) = blobs
        .reserve(&owner, "a.txt".into(), "a.txt".into(), 4)
        .await
        .unwrap();
    drop(admission);
    drop(blobs);
    assert!(!runtime.shutdown().await);
}
