use super::*;

#[tokio::test]
async fn download_reader_that_pauses_past_the_idle_deadline_can_continue() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = super::super::super::FileStashRuntime::initialize_with_preferences(
        root(&temp),
        FileStashPreferences {
            download_idle_seconds: 1,
            ..FileStashPreferences::default()
        },
    )
    .await;
    let blobs = runtime.blob_store().await.unwrap();
    let (reservation, admission) = blobs
        .reserve_for_owner("owner", "a".into(), "a".into(), 6)
        .await
        .unwrap();
    let id = blobs
        .write_reserved(
            reservation,
            admission,
            &b"abcdef"[..],
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let mut opened = blobs
        .open_blob(
            &super::super::super::PrincipalId::for_test("owner"),
            &id,
            6,
            false,
        )
        .await
        .unwrap();
    let mut part = [0_u8; 3];
    opened.read_exact(&mut part).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    opened.read_exact(&mut part).await.unwrap();
    assert_eq!(&part, b"def");
}

/// Occupy the single metadata writer for longer than one admission wait.
async fn hold_writer(
    store: &FileStashStore,
    duration: Duration,
) -> tokio::task::JoinHandle<Result<()>> {
    let (entered, wait) = tokio::sync::oneshot::channel();
    let store = store.clone();
    let held = tokio::spawn(async move {
        store
            .with_connection(move |_| {
                let _unused = entered.send(());
                std::thread::sleep(duration);
                Ok(())
            })
            .await
    });
    wait.await.unwrap();
    held
}

#[tokio::test]
async fn a_durable_upload_waits_for_a_busy_metadata_writer() {
    let temp = tempfile::TempDir::new().unwrap();
    let runtime = super::super::super::FileStashRuntime::initialize_with_preferences(
        root(&temp),
        preferences(),
    )
    .await;
    let blobs = runtime.blob_store().await.unwrap();
    let store = runtime.store().await.unwrap();
    let (reservation, admission) = blobs
        .reserve_for_owner("owner", "a".into(), "a".into(), 1)
        .await
        .unwrap();
    let held = hold_writer(&store, Duration::from_millis(600)).await;
    blobs
        .write_reserved(reservation, admission, &b"x"[..], CancellationToken::new())
        .await
        .expect("a durable upload must be committed, not refused");
    held.await.unwrap().unwrap();
    let usage = store.usage("owner".into()).await.unwrap();
    assert_eq!((usage.committed_bytes, usage.reserved_bytes), (1, 0));
}

#[tokio::test]
async fn releasing_a_reservation_waits_for_a_busy_metadata_writer() {
    let temp = tempfile::TempDir::new().unwrap();
    let runtime = super::super::super::FileStashRuntime::initialize_with_preferences(
        root(&temp),
        preferences(),
    )
    .await;
    let blobs = runtime.blob_store().await.unwrap();
    let store = runtime.store().await.unwrap();
    let (reservation, admission) = blobs
        .reserve_for_owner("owner", "a".into(), "a".into(), 1)
        .await
        .unwrap();
    let held = hold_writer(&store, Duration::from_millis(600)).await;
    store
        .set_upload_metadata(
            reservation.upload_id.clone(),
            crate::file_stash::UploadMetadata::default(),
        )
        .await
        .expect("describing an admitted upload waits its turn");
    held.await.unwrap().unwrap();
    let held = hold_writer(&store, Duration::from_millis(600)).await;
    store
        .cancel_upload(reservation.upload_id)
        .await
        .expect("releasing a reservation waits its turn");
    held.await.unwrap().unwrap();
    drop(admission);
    assert_eq!(store.usage("owner".into()).await.unwrap().reserved_bytes, 0);
}

#[tokio::test]
async fn an_upload_that_cannot_commit_releases_its_name_quota_and_blob() {
    let temp = tempfile::TempDir::new().unwrap();
    let runtime = super::super::super::FileStashRuntime::initialize_with_preferences(
        root(&temp),
        preferences(),
    )
    .await;
    let blobs = runtime.blob_store().await.unwrap();
    let store = runtime.store().await.unwrap();
    for blocked_step in [
        "CREATE TRIGGER refuse BEFORE INSERT ON files BEGIN SELECT RAISE(ABORT,'refused'); END",
        "CREATE TRIGGER refuse BEFORE UPDATE OF state ON pending_uploads BEGIN SELECT RAISE(ABORT,'refused'); END",
    ] {
        store
            .with_connection(move |connection| {
                connection
                    .execute_batch(blocked_step)
                    .map_err(FileStashStoreError::sqlite)
            })
            .await
            .unwrap();
        let (reservation, admission) = blobs
            .reserve_for_owner("owner", "a".into(), "a".into(), 1)
            .await
            .unwrap();
        let id = reservation.upload_id.clone();
        assert!(
            blobs
                .write_reserved(reservation, admission, &b"x"[..], CancellationToken::new())
                .await
                .is_err()
        );
        assert_eq!(regular_size(&blobs.blobs, &id).unwrap(), None);
        assert_eq!(
            store.usage("owner".into()).await.unwrap(),
            StashUsage::default()
        );
        store
            .with_connection(|connection| {
                connection
                    .execute_batch("DROP TRIGGER refuse")
                    .map_err(FileStashStoreError::sqlite)
            })
            .await
            .unwrap();
    }
    let (reservation, admission) = blobs
        .reserve_for_owner("owner", "a".into(), "a".into(), 1)
        .await
        .expect("the name is free for the retry");
    blobs
        .write_reserved(reservation, admission, &b"x"[..], CancellationToken::new())
        .await
        .unwrap();
}

#[tokio::test]
async fn an_upload_past_its_total_deadline_releases_its_reservation() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut limits = preferences();
    limits.upload_total_seconds = 1;
    limits.upload_idle_seconds = 30;
    let runtime =
        super::super::super::FileStashRuntime::initialize_with_preferences(root(&temp), limits)
            .await;
    let blobs = runtime.blob_store().await.unwrap();
    let store = runtime.store().await.unwrap();
    let (reservation, admission) = blobs
        .reserve_for_owner("owner", "a".into(), "a".into(), 2)
        .await
        .unwrap();
    let temp_name = format!("{}.part", reservation.upload_id);
    let (_stalled, reader) = tokio::io::duplex(8);
    assert!(matches!(
        blobs
            .write_reserved(reservation, admission, reader, CancellationToken::new())
            .await,
        Err(FileStashStoreError::Busy)
    ));
    assert_eq!(store.usage("owner".into()).await.unwrap().reserved_bytes, 0);
    assert_eq!(regular_size(&blobs.tmp, &temp_name).unwrap(), None);
}

/// Leave a published upload whose commit never happened, already expired.
async fn expired_published(
    blobs: &BlobStore,
    store: &FileStashStore,
    name: &str,
    expires_at: i64,
) -> String {
    let pending = store
        .reserve_upload(
            "owner".into(),
            name.into(),
            name.into(),
            1,
            expires_at,
            16,
            32,
            10,
        )
        .await
        .unwrap();
    let mut file = create_regular_exclusive(&blobs.blobs, &pending.upload_id).unwrap();
    file.write_all(b"x").unwrap();
    file.sync_all().unwrap();
    store
        .mark_blob_published(pending.upload_id.clone())
        .await
        .unwrap();
    pending.upload_id
}

#[tokio::test]
async fn one_failing_expired_upload_neither_blocks_the_rest_nor_the_next_start() {
    let temp = tempfile::TempDir::new().unwrap();
    let stash_root = root(&temp);
    let runtime = super::super::super::FileStashRuntime::initialize_with_preferences(
        stash_root.clone(),
        preferences(),
    )
    .await;
    let blobs = runtime.blob_store().await.unwrap();
    let store = runtime.store().await.unwrap();
    runtime.stop_janitor_for_test().await;
    let stuck = expired_published(&blobs, &store, "a", 0).await;
    let other = expired_published(&blobs, &store, "b", 1).await;
    super::super::super::store::inject_cancel_failure(stuck.clone(), 1);
    assert!(blobs.cleanup_expired().await.is_err());
    assert_eq!(store.usage("owner".into()).await.unwrap().reserved_bytes, 1);
    assert_eq!(regular_size(&blobs.blobs, &other).unwrap(), None);
    // The row still says the blob is published, so the blob must still be
    // there: restart recovery refuses a published row without its blob.
    blobs
        .scrub_integrity(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(regular_size(&blobs.blobs, &stuck).unwrap(), Some(1));
    runtime.shutdown().await;
    assert_eq!(
        super::super::super::FileStashRuntime::initialize_with_preferences(
            stash_root,
            preferences()
        )
        .await
        .wait_for_recovery()
        .await,
        super::super::super::FileStashStatus::Ready
    );
}

#[tokio::test]
async fn damaged_blobs_and_stray_entries_do_not_stop_cleanup() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut limits = preferences();
    // Small pages: the pass must also continue on later pages.
    limits.janitor_batch_size = 2;
    let stash_root = root(&temp);
    let runtime = super::super::super::FileStashRuntime::initialize_with_preferences(
        stash_root.clone(),
        limits,
    )
    .await;
    let blobs = runtime.blob_store().await.unwrap();
    runtime.stop_janitor_for_test().await;
    let mut ids = Vec::new();
    for name in ["a", "b", "c", "d", "e"] {
        let (reservation, admission) = blobs
            .reserve_for_owner("owner", name.into(), name.into(), 2)
            .await
            .unwrap();
        ids.push(
            blobs
                .write_reserved(reservation, admission, &b"xx"[..], CancellationToken::new())
                .await
                .unwrap(),
        );
    }
    let blob_dir = stash_root.join("blobs");
    let tmp_dir = stash_root.join("tmp");
    std::fs::remove_file(blob_dir.join(&ids[0])).unwrap();
    std::fs::write(blob_dir.join(&ids[2]), b"").unwrap();
    let mut orphans = Vec::new();
    for index in 0..5 {
        let path = blob_dir.join(format!("01J0000000000000000000000{index}"));
        drop(
            create_regular_exclusive(&blobs.blobs, path.file_name().unwrap().to_str().unwrap())
                .unwrap(),
        );
        orphans.push(path);
    }
    drop(create_regular_exclusive(&blobs.tmp, "left.part").unwrap());
    orphans.push(tmp_dir.join("left.part"));
    // Entries Labby never creates are left alone and stop nothing.
    for directory in [&blob_dir, &tmp_dir] {
        std::fs::write(directory.join("not_ours"), b"keep").unwrap();
        std::fs::create_dir(directory.join("01J00000000000000000000009")).unwrap();
    }

    let damaged = blobs
        .damaged_blobs(2, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((damaged.entries.count, damaged.missing), (2, 1));
    let sample = damaged.entries.sample;
    assert!(sample.contains(&ids[0]) && sample.contains(&ids[2]));
    blobs
        .scrub_integrity(CancellationToken::new())
        .await
        .expect("damage in one blob must not fail the whole pass");
    // While a listed blob is missing, the metadata may not describe the
    // blobs beside it, so only temporary files are reclaimed.
    assert!(!tmp_dir.join("left.part").exists());
    assert!(orphans[..5].iter().all(|orphan| orphan.exists()));
    // Deleting the file that lost its blob settles that. A resized blob
    // alone holds nothing back.
    runtime
        .store()
        .await
        .unwrap()
        .delete_file("owner".into(), ids[0].clone())
        .await
        .unwrap();
    blobs
        .scrub_integrity(CancellationToken::new())
        .await
        .unwrap();
    for orphan in &orphans {
        assert!(!orphan.exists(), "{} was not reclaimed", orphan.display());
    }
    for kept in [&ids[1], &ids[2], &ids[3], &ids[4]] {
        assert!(blob_dir.join(kept).exists());
    }
    for directory in [&blob_dir, &tmp_dir] {
        assert!(directory.join("not_ours").exists());
        assert!(directory.join("01J00000000000000000000009").exists());
    }
}

#[tokio::test]
async fn a_nearly_full_volume_refuses_a_save_before_anything_is_written() {
    let temp = tempfile::TempDir::new().unwrap();
    let mut limits = preferences();
    limits.min_free_disk_bytes = Some(u64::MAX);
    let runtime =
        super::super::super::FileStashRuntime::initialize_with_preferences(root(&temp), limits)
            .await;
    let blobs = runtime.blob_store().await.unwrap();
    let owner = super::super::super::PrincipalId::for_test("owner");
    assert!(matches!(
        blobs.reserve(&owner, "a".into(), "a".into(), 1).await,
        Err(FileStashStoreError::DiskLow)
    ));
    let usage = runtime.store().await.unwrap().usage("owner".into()).await;
    assert_eq!(usage.unwrap(), StashUsage::default());
    assert_eq!(
        std::fs::read_dir(root(&temp).join("tmp")).unwrap().count(),
        0
    );
}

/// Leave a published upload that replaces `name`, as a crash between the
/// blob's publication and its commit would.
async fn crashed_replace(blobs: &BlobStore, name: &str, body: &[u8]) -> String {
    let kind = UploadKind::Replace(crate::file_stash::Reader::Person);
    crashed_save(blobs, name, body, kind).await
}

async fn crashed_save(blobs: &BlobStore, name: &str, body: &[u8], kind: UploadKind) -> String {
    let pending = blobs
        .store
        .reserve_upload_within(
            "owner".into(),
            name.into(),
            name.into(),
            body.len() as u64,
            i64::MAX,
            UploadLimits {
                principal_quota: u64::MAX,
                instance_quota: u64::MAX,
                file_overhead: 0,
                max_live_files: None,
                max_instance_live_files: None,
                disk: None,
            },
            kind,
        )
        .await
        .unwrap();
    let temp_name = format!("{}.part", pending.upload_id);
    let mut file = create_regular_exclusive(&blobs.tmp, &temp_name).unwrap();
    file.write_all(body).unwrap();
    file.sync_all().unwrap();
    drop(file);
    publish_exclusive(&blobs.tmp, &temp_name, &blobs.blobs, &pending.upload_id).unwrap();
    sync_directory(&blobs.blobs).unwrap();
    blobs
        .store
        .mark_blob_published(pending.upload_id.clone())
        .await
        .unwrap();
    pending.upload_id
}

#[tokio::test]
async fn restart_finishes_a_replace_and_rolls_back_one_whose_name_was_taken() {
    let temp = tempfile::tempdir().unwrap();
    let stash_root = root(&temp);
    let roomy = FileStashPreferences {
        principal_quota_bytes: 32 + 8 * FILE_OVERHEAD_BYTES,
        instance_quota_bytes: 32 + 8 * FILE_OVERHEAD_BYTES,
        ..preferences()
    };
    let runtime = super::super::super::FileStashRuntime::initialize_with_preferences(
        stash_root.clone(),
        roomy.clone(),
    )
    .await;
    let blobs = runtime.blob_store().await.unwrap();
    let store = runtime.store().await.unwrap();
    runtime.stop_janitor_for_test().await;
    let save = |name: &'static str, body: &'static [u8]| {
        let blobs = blobs.clone();
        async move {
            let (reservation, admission) = blobs
                .reserve_for_owner("owner", name.into(), name.into(), body.len() as u64)
                .await
                .unwrap();
            blobs
                .write_reserved(reservation, admission, body, CancellationToken::new())
                .await
                .unwrap()
        }
    };
    let kept = save("a", b"old").await;
    let lost = save("b", b"old").await;
    let replacing = crashed_replace(&blobs, "a", b"newer").await;
    let stranded = crashed_replace(&blobs, "b", b"newer").await;
    // One that named the content it replaces, which is not there any more.
    let changed = save("c", b"old").await;
    let exact = UploadKind::ReplaceExact(crate::file_stash::Reader::Agent, changed.clone());
    let outdated = crashed_save(&blobs, "c", b"newer", exact).await;
    let (reservation, admission) = blobs
        .reserve_replacing(
            &crate::file_stash::PrincipalId::for_test("owner"),
            "c".into(),
            "c".into(),
            3,
            crate::file_stash::Reader::Agent,
        )
        .await
        .unwrap();
    blobs
        .write_reserved(
            reservation,
            admission,
            &b"now"[..],
            CancellationToken::new(),
        )
        .await
        .unwrap();
    // `b` goes away and another file takes its name before the restart.
    store.delete_file("owner".into(), lost).await.unwrap();
    let taker = save("b", b"x").await;
    runtime.shutdown().await;

    let restarted = super::super::super::FileStashRuntime::initialize_with_preferences(
        stash_root,
        roomy.clone(),
    )
    .await;
    assert_eq!(
        restarted.wait_for_recovery().await,
        super::super::super::FileStashStatus::Ready
    );
    let store = restarted.store().await.unwrap();
    let replaced = store.authorized_file("owner".into(), kept).await.unwrap();
    assert_eq!(
        (
            replaced.blob_key,
            replaced.size_bytes,
            replaced.version_count
        ),
        (replacing, 5, 1)
    );
    let untouched = store.authorized_file("owner".into(), taker).await.unwrap();
    assert_eq!((untouched.size_bytes, untouched.version_count), (1, 0));
    assert_eq!(
        store.usage("owner".into()).await.unwrap(),
        StashUsage {
            committed_bytes: 15,
            reserved_bytes: 0,
            live_files: 3,
            kept_versions: 2,
            owned_shared_file_count: 0,
        }
    );
    let restarted_blobs = restarted.blob_store().await.unwrap();
    for rolled_back in [stranded, outdated] {
        assert_eq!(
            regular_size(&restarted_blobs.blobs, &rolled_back).unwrap(),
            None
        );
    }
    restarted.shutdown().await;
}
