//! Saving over a name with `replace`: older versions, their limit, and usage.

use super::super::artifacts::StashVersion;
use super::*;

fn roomy() -> UploadLimits {
    UploadLimits {
        principal_quota: 1_000_000,
        instance_quota: 1_000_000,
        file_overhead: 0,
        max_live_files: Some(100),
        max_instance_live_files: None,
        disk: None,
    }
}

fn key(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_lowercase()
    } else {
        format!("{folder}/{}", name.to_lowercase())
    }
}

fn kind(replace: bool) -> UploadKind {
    if replace {
        UploadKind::Replace(Reader::Agent)
    } else {
        UploadKind::New
    }
}

/// Reserve and publish an upload of `bytes`, stopping before its commit.
async fn published_as(
    store: &FileStashStore,
    folder: &str,
    name: &str,
    bytes: u64,
    kind: UploadKind,
    retain_seconds: Option<u32>,
) -> Result<String> {
    let pending = store
        .reserve_upload_within(
            "owner".into(),
            name.into(),
            key(folder, name),
            bytes,
            i64::MAX,
            roomy(),
            kind,
        )
        .await?;
    let metadata = UploadMetadata {
        folder: folder.into(),
        content_type: format!("text/x-{bytes}"),
        retain_seconds,
        ..UploadMetadata::default()
    };
    store
        .set_upload_metadata(pending.upload_id.clone(), metadata)
        .await?;
    store.mark_blob_published(pending.upload_id.clone()).await?;
    Ok(pending.upload_id)
}

async fn published(
    store: &FileStashStore,
    folder: &str,
    name: &str,
    bytes: u64,
    replace: bool,
    retain_seconds: Option<u32>,
) -> Result<String> {
    published_as(store, folder, name, bytes, kind(replace), retain_seconds).await
}

/// Store `bytes` under a name. Returns the file's ID, the blob that holds the
/// bytes, and the blobs of older copies the save pushed out.
async fn save(
    store: &FileStashStore,
    folder: &str,
    name: &str,
    bytes: u64,
    replace: bool,
) -> Result<(String, String, Vec<String>)> {
    let upload_id = published(store, folder, name, bytes, replace, None).await?;
    let Committed { file_id, pruned } = store.commit(upload_id.clone()).await?;
    Ok((file_id, upload_id, pruned))
}

/// The owner's committed bytes and files, then everyone's.
async fn counted(store: &FileStashStore) -> (u64, u64, i64, i64) {
    let usage = store.usage("owner".into()).await.unwrap();
    let (bytes, files) = store
        .with_connection(|connection| {
            connection
                .query_row(
                    "SELECT committed_bytes,live_files FROM stash_instance_usage",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(FileStashStoreError::sqlite)
        })
        .await
        .unwrap();
    (usage.committed_bytes, usage.live_files, bytes, files)
}

async fn file(store: &FileStashStore, viewer: &str, file_id: &str) -> StashFile {
    store
        .authorized_file(viewer.into(), file_id.into())
        .await
        .unwrap()
}

/// The versions before the newest one, newest first.
async fn older(store: &FileStashStore, file_id: &str) -> Vec<StashVersion> {
    let mut versions = store
        .versions("owner".into(), file_id.into(), Reader::Person)
        .await
        .unwrap();
    let newest = versions.remove(0);
    let current = file(store, "owner", file_id).await;
    assert_eq!(
        (newest.blob_key, newest.size_bytes),
        (current.blob_key, current.size_bytes)
    );
    versions
}

async fn sizes(store: &FileStashStore, file_id: &str) -> Vec<u64> {
    let older = older(store, file_id).await;
    older.iter().map(|version| version.size_bytes).collect()
}

#[tokio::test]
async fn a_replace_keeps_the_file_its_grants_and_links_and_counts_the_older_copy() {
    let (_temp, store) = store().await;
    let (id, first_blob, _) = save(&store, "work", "Plan.md", 3, false).await.unwrap();
    assert_eq!(id, first_blob);
    store
        .create_grant("owner".into(), id.clone(), "reader".into())
        .await
        .unwrap();
    let token = store
        .create_link(StashLink {
            owner_principal_id: "owner".into(),
            target: LinkTarget::Download {
                file_id: id.clone(),
            },
            expires_at: i64::MAX,
        })
        .await
        .unwrap();
    // Without the flag the name is taken, as it always was.
    assert!(matches!(
        save(&store, "work", "plan.md", 5, false).await,
        Err(FileStashStoreError::Conflict)
    ));
    assert_eq!(counted(&store).await, (3, 1, 3, 1));

    let (replaced, second_blob, pruned) = save(&store, "work", "plan.md", 5, true).await.unwrap();
    assert_eq!(replaced, id);
    assert_eq!(pruned.len(), 0);
    let current = file(&store, "owner", &id).await;
    assert_eq!(
        (
            current.blob_key.as_str(),
            current.size_bytes,
            current.content_type.as_str(),
            current.version_count,
            current.display_name.as_str(),
            current.folder.as_str(),
        ),
        (second_blob.as_str(), 5, "text/x-5", 1, "Plan.md", "work")
    );
    // The reader keeps the file and learns nothing of its history.
    let shared = file(&store, "reader", &id).await;
    assert_eq!((shared.size_bytes, shared.version_count), (5, 0));
    assert!(matches!(
        store
            .versions("reader".into(), id.clone(), Reader::Person)
            .await,
        Err(FileStashStoreError::NotFound)
    ));
    assert_eq!(
        store.find_link(&token).await.unwrap().target,
        LinkTarget::Download {
            file_id: id.clone()
        }
    );
    let versions = older(&store, &id).await;
    assert_eq!(versions.len(), 1);
    assert_eq!(
        (versions[0].size_bytes, versions[0].content_type.as_str()),
        (3, "text/x-3")
    );
    // Both copies are charged, as bytes and never as a second file.
    assert_eq!(counted(&store).await, (8, 1, 8, 1));
    assert_eq!(
        store
            .referenced_blob_keys(vec![first_blob.clone(), second_blob.clone()])
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        store.committed_blob_keys(String::new(), 10).await.unwrap(),
        {
            let mut both = vec![(first_blob.clone(), 3), (second_blob.clone(), 5)];
            both.sort();
            both
        }
    );

    // Restoring swaps the two; nothing is lost.
    assert!(matches!(
        store
            .mutate_metadata(
                "reader".into(),
                id.clone(),
                MetadataMutation::RestoreVersion {
                    version: versions[0].version
                }
            )
            .await,
        Err(FileStashStoreError::NotFound)
    ));
    let restored = store
        .mutate_metadata(
            "owner".into(),
            id.clone(),
            MetadataMutation::RestoreVersion {
                version: versions[0].version,
            },
        )
        .await
        .unwrap();
    let MetadataReceipt::File(restored) = restored else {
        panic!("a restore answers with the file");
    };
    assert_eq!(
        (
            restored.blob_key.as_str(),
            restored.size_bytes,
            restored.version_count
        ),
        (first_blob.as_str(), 3, 1)
    );
    assert_eq!(sizes(&store, &id).await, [5]);
    assert_eq!(counted(&store).await, (8, 1, 8, 1));
    assert!(matches!(
        store
            .mutate_metadata(
                "owner".into(),
                id.clone(),
                MetadataMutation::RestoreVersion {
                    version: versions[0].version
                }
            )
            .await,
        Err(FileStashStoreError::NotFound)
    ));

    // Deleting the file hands back every blob it had.
    let blobs = store.delete_file("owner".into(), id).await.unwrap();
    assert_eq!(
        blobs.iter().collect::<HashSet<_>>(),
        HashSet::from([&first_blob, &second_blob])
    );
    assert_eq!(counted(&store).await, (0, 0, 0, 0));
    assert!(store.referenced_blob_keys(blobs).await.unwrap().is_empty());
}

#[tokio::test]
async fn ten_versions_are_kept_and_the_oldest_blob_is_handed_back() {
    let (_temp, store) = store().await;
    let (id, first_blob, _) = save(&store, "", "log", 100, false).await.unwrap();
    let mut blobs = vec![first_blob.clone()];
    for size in 1..=10 {
        let (same, blob, pruned) = save(&store, "", "log", size, true).await.unwrap();
        assert_eq!(same, id);
        if size == 10 {
            assert_eq!(pruned, [first_blob.clone()]);
        } else {
            assert!(pruned.is_empty(), "replace {size}");
        }
        blobs.push(blob);
    }
    // Newest first: the nine saves before the last one.
    assert_eq!(sizes(&store, &id).await, [9, 8, 7, 6, 5, 4, 3, 2, 1]);
    assert_eq!(file(&store, "owner", &id).await.version_count, 9);
    let kept: u64 = (1..=10).sum();
    assert_eq!(
        counted(&store).await,
        (kept, 1, i64::try_from(kept).unwrap(), 1)
    );
    let referenced = store.referenced_blob_keys(blobs.clone()).await.unwrap();
    assert_eq!(referenced.len(), 10);
    assert!(!referenced.contains(&first_blob));
    // A restore takes a number away in the middle, and the limit still holds.
    let middle = older(&store, &id).await[4].version;
    store
        .mutate_metadata(
            "owner".into(),
            id.clone(),
            MetadataMutation::RestoreVersion { version: middle },
        )
        .await
        .unwrap();
    assert_eq!(file(&store, "owner", &id).await.version_count, 9);
    let (_, _, pruned) = save(&store, "", "log", 11, true).await.unwrap();
    assert_eq!(pruned, [blobs[1].clone()]);
    assert_eq!(sizes(&store, &id).await, [5, 10, 9, 8, 7, 6, 4, 3, 2]);
}

/// The artifact `plan` as its agent shows it, with content of this length.
fn plan(bytes: u64) -> NewArtifact {
    NewArtifact {
        artifact_id: "plan".into(),
        title: "Plan".into(),
        agent: "codex".into(),
        session: "ahp-session:/one".into(),
        chat: "ahp-chat:/one".into(),
        digest: format!("digest-{bytes}"),
    }
}

/// Store `bytes` as the next version of the artifact `plan`.
async fn save_artifact(store: &FileStashStore, bytes: u64) -> String {
    let pending = store
        .reserve_upload_within(
            "owner".into(),
            "Plan.md".into(),
            artifacts::pending_name_key(&bytes.to_string()),
            bytes,
            i64::MAX,
            roomy(),
            UploadKind::Artifact("plan".into()),
        )
        .await
        .unwrap();
    store
        .set_upload_artifact(
            pending.upload_id.clone(),
            "text/markdown".into(),
            plan(bytes),
        )
        .await
        .unwrap();
    store
        .mark_blob_published(pending.upload_id.clone())
        .await
        .unwrap();
    store.commit_upload(pending.upload_id).await.unwrap()
}

#[tokio::test]
async fn an_artifact_is_not_saved_over_by_agents_and_its_older_version_can_come_back() {
    let (_temp, store) = store().await;
    let id = save_artifact(&store, 3).await;
    assert_eq!(save_artifact(&store, 4).await, id);
    // Also when the owner turned it on for them, which lets them read it.
    for allowed in [false, true] {
        store
            .mutate_metadata(
                "owner".into(),
                id.clone(),
                MetadataMutation::SetAgentAccess { allowed },
            )
            .await
            .unwrap();
        let reserved = store
            .reserve_upload_within(
                "owner".into(),
                "Plan.md".into(),
                key(artifacts::FOLDER, "Plan.md"),
                9,
                i64::MAX,
                roomy(),
                UploadKind::Replace(Reader::Agent),
            )
            .await;
        assert!(matches!(reserved, Err(FileStashStoreError::Conflict)));
    }
    let restore = |version| {
        let mutation = MetadataMutation::RestoreVersion { version };
        store.mutate_metadata("owner".into(), id.clone(), mutation)
    };
    restore(1).await.unwrap();
    let current = file(&store, "owner", &id).await;
    assert_eq!((current.size_bytes, current.version_count), (3, 1));
    assert_eq!(current.artifact.unwrap().version, 3);
    let kept = older(&store, &id).await;
    assert_eq!((kept[0].version, kept[0].size_bytes), (2, 4));
    assert!(matches!(
        restore(3).await,
        Err(FileStashStoreError::NotFound)
    ));
    // What its agent shows next is a version after the restored one.
    assert_eq!(save_artifact(&store, 5).await, id);
    let current = file(&store, "owner", &id).await;
    assert_eq!(current.artifact.unwrap().version, 4);
    assert_eq!(sizes(&store, &id).await, [3, 4]);
    assert_eq!(counted(&store).await, (12, 1, 12, 1));
}

#[tokio::test]
async fn undoing_an_owners_save_gives_an_artifact_its_agents_content_back() {
    let (_temp, store) = store().await;
    let id = save_artifact(&store, 3).await;
    let held = || store.has_artifact("owner".into(), plan(3));
    let before = file(&store, "owner", &id).await;
    assert!(held().await.unwrap());

    // Saves as its owner and returns the new blob.
    let save = async |bytes| {
        let upload = store
            .reserve_upload_within(
                "owner".into(),
                "Plan.md".into(),
                key(artifacts::FOLDER, "Plan.md"),
                bytes,
                i64::MAX,
                roomy(),
                UploadKind::Replace(Reader::Person),
            )
            .await
            .unwrap()
            .upload_id;
        store.mark_blob_published(upload.clone()).await.unwrap();
        assert_eq!(store.commit_upload(upload.clone()).await.unwrap(), id);
        upload
    };
    let undo = |blob: String| store.undo_save("owner".into(), id.clone(), blob);
    let refused = save(7).await;
    assert!(!held().await.unwrap());
    undo(refused).await.unwrap();
    // The same content from its agent is again no new version.
    assert_eq!(file(&store, "owner", &id).await, before);
    assert!(held().await.unwrap());

    // Also when two are undone, the older one first.
    let (first, second) = (save(5).await, save(6).await);
    undo(first).await.unwrap();
    assert!(!held().await.unwrap());
    undo(second).await.unwrap();
    assert_eq!(file(&store, "owner", &id).await, before);
    assert!(held().await.unwrap());

    // An earlier save of the owner's still counts after a later one is undone.
    save(8).await;
    let refused = save(9).await;
    undo(refused).await.unwrap();
    let current = file(&store, "owner", &id).await;
    assert_eq!(current.size_bytes, 8);
    assert_eq!(current.artifact.unwrap().version, 2);
    assert!(!held().await.unwrap());
}

#[tokio::test]
async fn an_agent_does_not_save_over_a_file_that_is_off_for_it() {
    let (_temp, store) = store().await;
    let (id, _, _) = save(&store, "", "a", 1, false).await.unwrap();
    store
        .mutate_metadata(
            "owner".into(),
            id.clone(),
            MetadataMutation::SetAgentAccess { allowed: false },
        )
        .await
        .unwrap();
    let reserve = |reader| {
        store.reserve_upload_within(
            "owner".into(),
            "a".into(),
            "a".into(),
            2,
            i64::MAX,
            roomy(),
            UploadKind::Replace(reader),
        )
    };
    assert!(matches!(
        reserve(Reader::Agent).await,
        Err(FileStashStoreError::Conflict)
    ));
    // Its owner does, and it stays off.
    let upload = reserve(Reader::Person).await.unwrap().upload_id;
    store.mark_blob_published(upload.clone()).await.unwrap();
    assert_eq!(store.commit_upload(upload).await.unwrap(), id);
    let current = file(&store, "owner", &id).await;
    assert_eq!((current.size_bytes, current.version_count), (2, 1));
    assert!(!current.agent_access);
}

#[tokio::test]
async fn a_replace_of_a_free_name_or_in_another_folder_is_an_ordinary_save() {
    let (_temp, store) = store().await;
    let (free, free_blob, _) = save(&store, "one", "a", 1, true).await.unwrap();
    assert_eq!(free, free_blob);
    let (other_folder, _, _) = save(&store, "two", "a", 2, true).await.unwrap();
    assert_ne!(other_folder, free);
    let (unfiled, _, _) = save(&store, "", "a", 3, true).await.unwrap();
    assert_ne!(unfiled, free);
    for id in [&free, &other_folder, &unfiled] {
        assert_eq!(file(&store, "owner", id).await.version_count, 0);
    }
    assert_eq!(counted(&store).await, (6, 3, 6, 3));
    // Another owner's file of the same name is not this owner's to replace.
    let theirs = store
        .reserve_upload_within(
            "other".into(),
            "a".into(),
            key("one", "a"),
            4,
            i64::MAX,
            roomy(),
            kind(true),
        )
        .await
        .unwrap();
    store
        .mark_blob_published(theirs.upload_id.clone())
        .await
        .unwrap();
    let their_file = store.commit_upload(theirs.upload_id.clone()).await.unwrap();
    assert_eq!(their_file, theirs.upload_id);
    assert_eq!(file(&store, "owner", &free).await.size_bytes, 1);
}

#[tokio::test]
async fn a_replace_at_the_file_limit_is_not_one_file_too_many() {
    let (_temp, store) = store().await;
    let reserve = |name: &str, replace| {
        store.reserve_upload_within(
            "owner".into(),
            name.into(),
            name.into(),
            1,
            i64::MAX,
            UploadLimits {
                max_live_files: Some(1),
                ..roomy()
            },
            kind(replace),
        )
    };
    let first = reserve("a", false).await.unwrap();
    store
        .mark_blob_published(first.upload_id.clone())
        .await
        .unwrap();
    store.commit_upload(first.upload_id).await.unwrap();
    assert!(matches!(
        reserve("b", true).await,
        Err(FileStashStoreError::QuotaExceeded)
    ));
    reserve("a", true).await.unwrap();
}

#[tokio::test]
async fn undoing_a_replace_gives_the_file_back_exactly_what_it_held() {
    let (_temp, store) = store().await;
    let upload = published(&store, "", "a", 3, false, Some(600))
        .await
        .unwrap();
    let id = store.commit_upload(upload).await.unwrap();
    store
        .with_connection(|connection| {
            // An older save, so that a changed date would show.
            connection
                .execute("UPDATE files SET updated_at=updated_at-50", [])
                .map_err(FileStashStoreError::sqlite)
        })
        .await
        .unwrap();
    let before = file(&store, "owner", &id).await;
    assert!(before.expires_at.is_some());

    let (_, refused, _) = save(&store, "", "a", 7, true).await.unwrap();
    let replaced = file(&store, "owner", &id).await;
    assert_eq!((replaced.size_bytes, replaced.expires_at), (7, None));
    assert_eq!(
        store
            .undo_save("owner".into(), id.clone(), refused.clone())
            .await
            .unwrap(),
        [refused.clone()]
    );
    assert_eq!(file(&store, "owner", &id).await, before);
    assert_eq!(sizes(&store, &id).await.len(), 0);
    assert_eq!(counted(&store).await, (3, 1, 3, 1));
    assert!(
        store
            .referenced_blob_keys(vec![refused.clone()])
            .await
            .unwrap()
            .is_empty()
    );
    // Undoing it twice changes nothing.
    assert_eq!(
        store
            .undo_save("owner".into(), id.clone(), refused)
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(file(&store, "owner", &id).await, before);

    // A replace that landed after the refused one stays; only the refused
    // content goes.
    let (_, refused, _) = save(&store, "", "a", 4, true).await.unwrap();
    let (_, later, _) = save(&store, "", "a", 5, true).await.unwrap();
    assert_eq!(sizes(&store, &id).await, [4, 3]);
    assert_eq!(
        store
            .undo_save("owner".into(), id.clone(), refused.clone())
            .await
            .unwrap(),
        [refused]
    );
    assert_eq!(file(&store, "owner", &id).await.blob_key, later);
    assert_eq!(sizes(&store, &id).await, [3]);
    assert_eq!(counted(&store).await, (8, 1, 8, 1));
}

#[tokio::test]
async fn a_replace_whose_file_went_away_is_saved_under_its_name_or_refused() {
    let (_temp, store) = store().await;
    let (id, _, _) = save(&store, "", "a", 1, false).await.unwrap();
    let upload = published(&store, "", "a", 2, true, None).await.unwrap();
    store.delete_file("owner".into(), id.clone()).await.unwrap();
    let Committed {
        file_id: saved,
        pruned,
    } = store.commit(upload.clone()).await.unwrap();
    assert_eq!((saved.as_str(), pruned.len()), (upload.as_str(), 0));
    let stored = file(&store, "owner", &saved).await;
    assert_eq!(
        (stored.display_name.as_str(), stored.version_count),
        ("a", 0)
    );

    // The name went to another file meanwhile: a conflict, like any save.
    let upload = published(&store, "", "a", 3, true, None).await.unwrap();
    store.delete_file("owner".into(), saved).await.unwrap();
    let (taker, _, _) = save(&store, "", "a", 4, false).await.unwrap();
    assert!(matches!(
        store.commit_upload(upload.clone()).await,
        Err(FileStashStoreError::Conflict)
    ));
    assert!(store.cancel_upload(upload).await.unwrap());
    assert_eq!(file(&store, "owner", &taker).await.size_bytes, 4);
    assert_eq!(counted(&store).await, (4, 1, 4, 1));

    // A file that was renamed meanwhile is no longer the one to replace.
    let upload = published(&store, "", "a", 5, true, None).await.unwrap();
    store
        .rename_file("owner".into(), taker.clone(), "b".into(), "b".into())
        .await
        .unwrap();
    let saved = store.commit_upload(upload.clone()).await.unwrap();
    assert_eq!(saved, upload);
    assert_eq!(file(&store, "owner", &taker).await.version_count, 0);
}

#[tokio::test]
async fn an_expired_file_takes_the_blobs_of_its_older_copies_with_it() {
    let (_temp, store) = store().await;
    let (id, first_blob, _) = save(&store, "", "a", 1, false).await.unwrap();
    let (_, second_blob, _) = save(&store, "", "a", 2, true).await.unwrap();
    let (kept, kept_blob, _) = save(&store, "", "b", 3, false).await.unwrap();
    store.expire_file_now(id).await;
    assert_eq!(
        store.delete_expired(10).await.unwrap(),
        [second_blob, first_blob]
    );
    assert_eq!(counted(&store).await, (3, 1, 3, 1));
    assert_eq!(file(&store, "owner", &kept).await.blob_key, kept_blob);
}

#[tokio::test]
async fn files_deleted_together_hand_back_the_blobs_of_their_older_copies() {
    let (_temp, store) = store().await;
    let (a, a_first, _) = save(&store, "", "a", 1, false).await.unwrap();
    let (_, a_second, _) = save(&store, "", "a", 2, true).await.unwrap();
    let (b, b_blob, _) = save(&store, "", "b", 3, false).await.unwrap();
    let deleted = store
        .delete_files_checked(
            "owner".into(),
            vec![(a, None), (b, None)],
            Reader::Person,
            || Ok::<(), std::convert::Infallible>(()),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(deleted, [a_first, a_second, b_blob]);
    assert_eq!(counted(&store).await, (0, 0, 0, 0));
}

#[tokio::test]
async fn undoing_a_new_file_deletes_it_unless_another_save_replaced_it() {
    let (_temp, store) = store().await;
    let (id, refused, _) = save(&store, "", "a", 1, false).await.unwrap();
    let undo = |id: &str, blob: &str| store.undo_save("owner".into(), id.into(), blob.into());
    assert_eq!(undo(&id, &refused).await.unwrap(), [refused.clone()]);
    assert_eq!(counted(&store).await, (0, 0, 0, 0));

    let (id, refused, _) = save(&store, "", "a", 2, false).await.unwrap();
    let (_, later, _) = save(&store, "", "a", 5, true).await.unwrap();
    assert_eq!(undo(&id, &refused).await.unwrap(), [refused.clone()]);
    let kept = file(&store, "owner", &id).await;
    assert_eq!((kept.blob_key, kept.version_count), (later, 0));
    assert_eq!(counted(&store).await, (5, 1, 5, 1));
}

#[tokio::test]
async fn a_file_that_is_shared_during_an_unasked_save_keeps_its_content() {
    let (_temp, store) = store().await;
    let first = published(&store, "agents", "a.md", 3, false, Some(3600)).await;
    let shared = store.commit(first.unwrap()).await.unwrap().file_id;
    let mut copy = None;
    // Until then, the next save is its next version. After that, each goes to
    // the same copy beside it, until that expires while one is being saved.
    for (grant, same, expires) in [
        (false, true, false),
        (true, false, false),
        (true, false, false),
        (true, false, true),
    ] {
        if copy.is_some() {
            store
                .with_connection(|connection| {
                    connection
                        .execute("DELETE FROM grants", [])
                        .map_err(FileStashStoreError::sqlite)
                })
                .await
                .unwrap();
        }
        let pending = store
            .reserve_upload_within(
                "owner".into(),
                "a.md".into(),
                key("agents", "a.md"),
                4,
                i64::MAX,
                roomy(),
                UploadKind::Unasked,
            )
            .await
            .unwrap();
        assert_eq!(pending.display_name, "a.md");
        let metadata = UploadMetadata {
            folder: "agents".into(),
            content_type: "text/x-4".into(),
            retain_seconds: Some(3600),
            ..UploadMetadata::default()
        };
        let id = pending.upload_id;
        store
            .set_upload_metadata(id.clone(), metadata)
            .await
            .unwrap();
        store.mark_blob_published(id.clone()).await.unwrap();
        if grant {
            store
                .create_grant("owner".into(), shared.clone(), "reader".into())
                .await
                .unwrap();
        }
        let gone = if expires { copy.take() } else { None };
        if let Some(gone) = &gone {
            store.expire_file_now(String::clone(gone)).await;
        }
        let saved = store.commit(id).await.unwrap().file_id;
        assert_eq!(saved == shared, same, "shared meanwhile: {grant}");
        assert_ne!(Some(&saved), gone.as_ref());
        if grant {
            assert_eq!(copy.get_or_insert_with(|| saved.clone()), &saved);
        }
        let name = file(&store, "owner", &saved).await.display_name;
        let expected = if grant { "a (2).md" } else { "a.md" };
        assert_eq!(name, expected);
    }
}

#[tokio::test]
async fn an_unasked_save_needs_room_for_the_file_that_it_can_become() {
    let (_temp, store) = store().await;
    let first = published(&store, "agents", "a.md", 3, false, Some(3600)).await;
    store.commit(first.unwrap()).await.unwrap();
    for (kind, fits) in [
        (UploadKind::Unasked, false),
        (UploadKind::Replace(Reader::Agent), true),
    ] {
        let full = UploadLimits {
            max_live_files: Some(1),
            ..roomy()
        };
        let reserved = store
            .reserve_upload_within(
                "owner".into(),
                "a.md".into(),
                key("agents", "a.md"),
                4,
                i64::MAX,
                full,
                kind,
            )
            .await;
        assert_eq!(reserved.is_ok(), fits, "{reserved:?}");
    }
}

/// A save that names the content it replaces is refused when it is stored if
/// anything happened to the file since it was reserved. That is the same commit
/// that recovery runs for an upload which a restart interrupted.
#[tokio::test]
async fn an_exact_replace_is_refused_when_the_file_changed_after_it_was_reserved() {
    #[derive(Clone, Copy, Debug)]
    enum Meanwhile {
        Nothing,
        Saved,
        Restored,
        Renamed,
        Moved,
        Deleted,
    }
    use Meanwhile::*;
    for meanwhile in [Nothing, Saved, Restored, Renamed, Moved, Deleted] {
        let (_temp, store) = store().await;
        save(&store, "", "plan.md", 1, false).await.unwrap();
        let (id, blob, _) = save(&store, "", "plan.md", 2, true).await.unwrap();
        let exact = |blob: &str| UploadKind::ReplaceExact(Reader::Agent, blob.to_owned());
        assert!(
            matches!(
                published_as(&store, "", "plan.md", 9, exact("other"), None).await,
                Err(FileStashStoreError::Conflict)
            ),
            "content the file does not hold is refused at once"
        );
        let upload = published_as(&store, "", "plan.md", 9, exact(&blob), None)
            .await
            .unwrap();
        match meanwhile {
            Nothing => {
                let committed = store.commit(upload).await.unwrap();
                assert_eq!(committed.file_id, id);
                assert_eq!(file(&store, "owner", &id).await.size_bytes, 9);
                continue;
            }
            Saved => {
                save(&store, "", "plan.md", 3, true).await.unwrap();
            }
            Restored => {
                let mutation = MetadataMutation::RestoreVersion { version: 1 };
                store
                    .mutate_metadata("owner".into(), id.clone(), mutation)
                    .await
                    .unwrap();
            }
            Renamed => {
                store
                    .rename_file(
                        "owner".into(),
                        id.clone(),
                        "other.md".into(),
                        "other.md".into(),
                    )
                    .await
                    .unwrap();
            }
            Moved => {
                store
                    .move_file("owner".into(), id.clone(), "work".into())
                    .await
                    .unwrap();
            }
            Deleted => {
                store.delete_file("owner".into(), id.clone()).await.unwrap();
            }
        }
        let before = counted(&store).await;
        assert!(
            matches!(
                store.commit(upload).await,
                Err(FileStashStoreError::Conflict)
            ),
            "{meanwhile:?}"
        );
        assert_eq!(counted(&store).await, before, "{meanwhile:?}");
        if !matches!(meanwhile, Deleted) {
            assert_ne!(
                file(&store, "owner", &id).await.size_bytes,
                9,
                "{meanwhile:?}"
            );
        }
    }
}
