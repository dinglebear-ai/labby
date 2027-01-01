//! Limits, expiry, temp folders, links, and deletes of several files.

use super::*;

/// Store a file whose name is `folder/name`, as an upload would.
pub(super) async fn stored(
    store: &FileStashStore,
    owner: &str,
    folder: &str,
    name: &str,
    retain_seconds: Option<u32>,
) -> String {
    let key = if folder.is_empty() {
        name.to_lowercase()
    } else {
        format!("{folder}/{}", name.to_lowercase())
    };
    let pending = store
        .reserve_upload(owner.into(), name.into(), key, 1, i64::MAX, 100, 100, 100)
        .await
        .unwrap();
    let metadata = UploadMetadata {
        folder: folder.into(),
        content_type: "image/png".into(),
        retain_seconds,
        saved_by: Some("triage (test-app)".into()),
        replace: false,
    };
    store
        .set_upload_metadata(pending.upload_id.clone(), metadata)
        .await
        .unwrap();
    store
        .mark_blob_published(pending.upload_id.clone())
        .await
        .unwrap();
    store.commit_upload(pending.upload_id).await.unwrap()
}

#[tokio::test]
async fn empty_files_use_up_the_quota_and_disk_space_is_kept_free() {
    let (temp, store) = store().await;
    let reserve = |owner: &str, name: &str, bytes, instance_quota, keep_free| {
        store.reserve_upload_within(
            owner.into(),
            name.into(),
            format!("{owner}/{name}"),
            bytes,
            i64::MAX,
            UploadLimits {
                principal_quota: 2 * FILE_OVERHEAD_BYTES,
                instance_quota,
                file_overhead: FILE_OVERHEAD_BYTES,
                max_live_files: None,
                max_instance_live_files: None,
                disk: Some(DiskReserve {
                    directory: Arc::new(std::fs::File::open(temp.path()).unwrap()),
                    keep_free: Some(keep_free),
                }),
            },
            UploadKind::New,
        )
    };
    let roomy = 100 * FILE_OVERHEAD_BYTES;
    // Files of no size at all still fill the owner's share, then everyone's.
    for name in ["a", "b", "c"] {
        reserve("owner", name, 0, roomy, 1).await.unwrap();
    }
    assert!(matches!(
        reserve("owner", "d", 0, roomy, 1).await,
        Err(FileStashStoreError::QuotaExceeded)
    ));
    assert!(matches!(
        reserve("other", "a", 1, 3 * FILE_OVERHEAD_BYTES, 1).await,
        Err(FileStashStoreError::QuotaExceeded)
    ));
    // The quota has room, but the volume must keep more free than it has.
    assert!(matches!(
        reserve("other", "a", 1, roomy, u64::MAX).await,
        Err(FileStashStoreError::DiskLow)
    ));
    reserve("other", "a", 1, roomy, 0).await.unwrap();
}

#[test]
fn the_free_space_kept_by_default_fits_the_volume() {
    const GIB: u64 = 1024 * 1024 * 1024;
    let temp = tempfile::tempdir().unwrap();
    let disk = |keep_free| DiskReserve {
        directory: Arc::new(std::fs::File::open(temp.path()).unwrap()),
        keep_free,
    };
    assert_eq!(disk(None).spendable_of(20 * GIB, 1_000 * GIB), 15 * GIB);
    assert_eq!(disk(None).spendable_of(3 * GIB, 20 * GIB), GIB);
    assert_eq!(disk(None).spendable_of(GIB, 20 * GIB), 0);
    assert_eq!(disk(Some(GIB)).spendable_of(3 * GIB, 20 * GIB), 2 * GIB);
}

#[tokio::test]
async fn without_a_count_limit_only_bytes_are_limited() {
    let (_temp, store) = store().await;
    let reserve = |n: u32, bytes| {
        store.reserve_upload_within(
            "owner".into(),
            n.to_string(),
            n.to_string(),
            bytes,
            i64::MAX,
            within(1_500, 20_000, None, None),
            UploadKind::New,
        )
    };
    for n in 0..1_200 {
        reserve(n, 1).await.unwrap();
    }
    reserve(1_200, 300).await.unwrap();
    assert!(matches!(
        reserve(1_201, 1).await,
        Err(FileStashStoreError::QuotaExceeded)
    ));
}

#[tokio::test]
async fn search_covers_every_file_and_only_its_name() {
    let (_temp, store) = store().await;
    let old = stored(&store, "owner", "Needles", "Relay-Page.png", None).await;
    let loose = stored(&store, "owner", "", "relay-page.txt", None).await;
    for n in 0..40 {
        stored(&store, "owner", "Needles", &format!("{n}.png"), None).await;
    }
    let find = |query: &str, folder: Option<&str>, limit| {
        let filter = ListFilter {
            reader: Reader::Person,
            folder: folder.map(Into::into),
            artifact_id: None,
            search: Some(query.into()),
            in_agents_space: None,
        };
        store.list_matching_files("owner".into(), None, limit, filter)
    };
    // Both are older than a page of others and still come back at once.
    let found = find("relay-page", None, 2).await.unwrap();
    let ids: HashSet<_> = found.iter().map(|file| file.file_id.clone()).collect();
    assert_eq!(ids, HashSet::from([old.clone(), loose]));
    let found = find("relay-page", Some("Needles"), 5).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].file_id, old);
    // A folder's name is no part of its files' names, and nothing in a
    // query is a pattern.
    assert_eq!(find("needles", None, 5).await.unwrap().len(), 0);
    assert_eq!(find("%", None, 5).await.unwrap().len(), 0);
}

#[tokio::test]
async fn an_expired_file_is_gone_for_everyone_before_it_is_reclaimed() {
    let (_temp, store) = store().await;
    let kept = stored(&store, "owner", "work", "kept.png", None).await;
    let short = stored(&store, "owner", "work", "short.png", Some(60)).await;
    let owner = || "owner".to_owned();
    store
        .create_grant(owner(), short.clone(), "reader".into())
        .await
        .unwrap();
    let before = store.authorized_file(owner(), short.clone()).await.unwrap();
    assert_eq!(before.expires_at, Some(before.created_at + 60));
    assert_eq!(
        store
            .authorized_file(owner(), kept.clone())
            .await
            .unwrap()
            .expires_at,
        None
    );
    assert_eq!(store.delete_expired(10).await.unwrap().len(), 0);

    store.expire_file_now(short.clone()).await;
    for principal in ["owner", "reader"] {
        assert!(matches!(
            store.authorized_file(principal.into(), short.clone()).await,
            Err(FileStashStoreError::NotFound)
        ));
    }
    let listed = store.list_files(owner(), None, 10).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        store
            .list_folders(owner(), None, 10, Reader::Person)
            .await
            .unwrap(),
        [("work".to_owned(), 1)]
    );
    assert!(matches!(
        store.delete_file(owner(), short.clone()).await,
        Err(FileStashStoreError::NotFound)
    ));
    assert!(matches!(
        store.move_file(owner(), short.clone(), String::new()).await,
        Err(FileStashStoreError::NotFound)
    ));
    assert_eq!(store.delete_expired(10).await.unwrap(), [short]);
    let usage = store.usage(owner()).await.unwrap();
    assert_eq!((usage.live_files, usage.committed_bytes), (1, 1));
    store.authorized_file(owner(), kept).await.unwrap();
}

#[test]
fn a_temp_folder_is_known_by_a_whole_part_of_its_name() {
    for folder in [
        "temp",
        "triage-temp",
        "Triage-Temp",
        "vml/temp/x",
        "a-temp/b",
    ] {
        assert!(is_temp_folder(folder), "{folder}");
    }
    for folder in ["", "attempt", "templates", "temp-notes", "mytemp", "tmp"] {
        assert!(!is_temp_folder(folder), "{folder}");
    }
}

#[tokio::test]
async fn a_file_moved_out_of_a_temp_folder_is_kept() {
    let (_temp, store) = store().await;
    let move_to = async |id: &str, folder: &str| {
        store
            .move_file("owner".into(), id.into(), folder.into())
            .await
            .unwrap()
            .expires_at
            .is_some()
    };
    let id = stored(&store, "owner", "triage-temp", "a.png", Some(60)).await;
    assert!(move_to(&id, "other-temp").await);
    assert!(!move_to(&id, "triage").await);
    // One saved as temporary elsewhere keeps its end wherever it goes.
    let id = stored(&store, "owner", "triage", "b.png", Some(60)).await;
    assert!(move_to(&id, "vml").await);
    assert!(move_to(&id, "vml-temp").await);
}

#[tokio::test]
async fn only_the_owner_sees_who_saved_a_file() {
    let (_temp, store) = store().await;
    let id = stored(&store, "owner", "work", "a.png", None).await;
    store
        .create_grant("owner".into(), id.clone(), "reader".into())
        .await
        .unwrap();
    let saver = async |who: &str| {
        store
            .authorized_file(who.into(), id.clone())
            .await
            .unwrap()
            .saved_by
    };
    assert_eq!(saver("owner").await.as_deref(), Some("triage (test-app)"));
    assert_eq!(saver("reader").await, None);
    let listed = store.list_files("reader".into(), None, 5).await.unwrap();
    assert_eq!(listed[0].saved_by, None);
}

#[tokio::test]
async fn an_expired_name_is_free_at_once() {
    let (_temp, store) = store().await;
    let old = stored(&store, "owner", "work", "same.png", Some(60)).await;
    store.expire_file_now(old).await;
    let new = stored(&store, "owner", "work", "same.png", Some(60)).await;
    store.expire_file_now(new).await;
    let other = stored(&store, "owner", "work", "other.png", None).await;
    store
        .rename_file("owner".into(), other, "same.png".into(), "same.png".into())
        .await
        .unwrap();
}

#[tokio::test]
async fn several_files_are_deleted_together_or_not_at_all() {
    let (_temp, store) = store().await;
    let ids = [
        stored(&store, "owner", "work", "a.png", None).await,
        stored(&store, "owner", "work", "b.png", None).await,
    ];
    let foreign = stored(&store, "other", "work", "c.png", None).await;
    let delete = |ids: Vec<String>, allowed: bool| {
        let files = ids.into_iter().map(|id| (id, None)).collect();
        store.delete_files_checked("owner".into(), files, Reader::Person, move || {
            if allowed { Ok(()) } else { Err("denied") }
        })
    };
    let mut mixed = ids.to_vec();
    mixed.push(foreign.clone());
    assert!(matches!(
        delete(mixed, true).await,
        Err(FileStashStoreError::NotFound)
    ));
    assert!(matches!(
        delete(ids.to_vec(), false).await,
        Ok(Err("denied"))
    ));
    assert_eq!(store.usage("owner".into()).await.unwrap().live_files, 2);
    let folder = store
        .owned_files_in_folder("owner".into(), "work".into(), Reader::Person)
        .await
        .unwrap();
    assert_eq!(folder.len(), 2, "another owner's file is not in it");
    assert_eq!(delete(ids.to_vec(), true).await.unwrap().unwrap(), ids);
    assert_eq!(store.usage("owner".into()).await.unwrap().live_files, 0);
    store
        .authorized_file("other".into(), foreign)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_link_is_used_once_and_kept_only_as_a_hash() {
    let (_temp, store) = store().await;
    let file_id = stored(&store, "owner", "", "a.png", None).await;
    let link = |expires_at| StashLink {
        owner_principal_id: "owner".into(),
        target: LinkTarget::Download {
            file_id: file_id.clone(),
        },
        expires_at,
    };
    let token = store.create_link(link(i64::MAX)).await.unwrap();
    assert_eq!(token.len(), 96);
    store.find_link(&token).await.unwrap();
    let (one, other) = tokio::join!(store.take_link(&token), store.take_link(&token));
    assert_eq!(usize::from(one.is_ok()) + usize::from(other.is_ok()), 1);
    assert!(store.find_link(&token).await.is_err());
    store
        .restore_link(&token, one.or(other).unwrap())
        .await
        .unwrap();
    let mut forged = token.clone().into_bytes();
    forged[0] = if forged[0] == b'0' { b'1' } else { b'0' };
    for unknown in [
        String::from_utf8(forged).unwrap(),
        "zz".into(),
        String::new(),
    ] {
        assert!(matches!(
            store.take_link(&unknown).await,
            Err(FileStashStoreError::NotFound)
        ));
    }
    let hash = link_token_hash(&token);
    let stored: String = store
        .with_connection(|connection| {
            connection
                .query_row("SELECT token_hash FROM links", [], |row| row.get(0))
                .map_err(FileStashStoreError::sqlite)
        })
        .await
        .unwrap();
    assert_eq!(stored, hash);

    let late = store.create_link(link(1)).await.unwrap();
    assert!(store.take_link(&late).await.is_err());
    store.delete_expired(1).await.unwrap();
    // A link goes with its file.
    store.delete_file("owner".into(), file_id).await.unwrap();
    let left: i64 = store
        .with_connection(|connection| {
            connection
                .query_row("SELECT COUNT(*) FROM links", [], |row| row.get(0))
                .map_err(FileStashStoreError::sqlite)
        })
        .await
        .unwrap();
    assert_eq!(left, 0);
}
