//! The text index: what it holds, who it answers, and when it is stale.

use super::*;

/// Store a one-byte file named `folder/name` for `owner`.
async fn stored(store: &FileStashStore, owner: &str, folder: &str, name: &str) -> String {
    replacing(store, owner, folder, name, false).await
}

async fn replacing(
    store: &FileStashStore,
    owner: &str,
    folder: &str,
    name: &str,
    replace: bool,
) -> String {
    let key = if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    };
    let pending = store
        .reserve_upload_within(
            owner.into(),
            name.into(),
            key,
            1,
            i64::MAX,
            within(1_000, 1_000, Some(100), None),
            if replace {
                UploadKind::Replace(Reader::Person)
            } else {
                UploadKind::New
            },
        )
        .await
        .unwrap();
    let metadata = UploadMetadata {
        folder: folder.into(),
        content_type: "application/octet-stream".into(),
        ..UploadMetadata::default()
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

async fn index(store: &FileStashStore, file_id: &str, text: Option<&str>) {
    let blob_key = store.file_holding_blob_of(file_id).await;
    store
        .set_file_text(file_id.into(), blob_key, text.map(Into::into))
        .await
        .unwrap();
}

impl FileStashStore {
    /// The blob a file reads now.
    async fn file_holding_blob_of(&self, file_id: &str) -> String {
        let file_id = file_id.to_owned();
        self.with_connection(move |connection| {
            connection
                .query_row(
                    "SELECT blob_key FROM files WHERE file_id=?1",
                    [&file_id],
                    |row| row.get(0),
                )
                .map_err(FileStashStoreError::sqlite)
        })
        .await
        .unwrap()
    }
}

async fn find(
    store: &FileStashStore,
    principal: &str,
    folder: Option<&str>,
    terms: &str,
) -> Vec<(String, String)> {
    store
        .search_text(
            principal.into(),
            None,
            10,
            folder.map(Into::into),
            terms.into(),
            Reader::Person,
        )
        .await
        .unwrap()
        .into_iter()
        .map(|(file, snippet)| (file.file_id, snippet))
        .collect()
}

async fn indexed_rows(store: &FileStashStore) -> (i64, i64) {
    store
        .with_connection(|connection| {
            connection
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM file_text),(SELECT COUNT(*) FROM file_text_state)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(FileStashStoreError::sqlite)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn indexed_text_is_found_only_by_those_who_may_read_the_file() {
    let (_temp, store) = store().await;
    let notes = stored(&store, "owner", "birds", "notes.md").await;
    let other = stored(&store, "owner", "", "other.md").await;
    let binary = stored(&store, "owner", "", "heron.bin").await;
    let theirs = stored(&store, "stranger", "", "theirs.md").await;
    assert_eq!(
        store
            .files_without_text(String::new(), 10)
            .await
            .unwrap()
            .len(),
        4
    );
    index(&store, &notes, Some("The quiet heron\nnests by the river")).await;
    index(&store, &other, Some("nothing to see")).await;
    index(&store, &binary, None).await;
    index(&store, &theirs, Some("a stranger's heron")).await;
    assert!(
        store
            .files_without_text(String::new(), 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(indexed_rows(&store).await, (3, 4));

    let found = find(&store, "owner", None, "\"heron\"*").await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, notes);
    assert!(found[0].1.contains("heron"), "{}", found[0].1);
    assert!(!found[0].1.contains("stranger"));
    // Every word must match, each as the start of a word, in any case.
    assert_eq!(
        find(&store, "owner", None, "\"HER\"* \"riv\"*").await.len(),
        1
    );
    assert!(
        find(&store, "owner", None, "\"heron\"* \"absent\"*")
            .await
            .is_empty()
    );
    assert!(find(&store, "owner", None, "\"eron\"*").await.is_empty());
    assert_eq!(
        find(&store, "owner", Some("birds"), "\"heron\"*")
            .await
            .len(),
        1
    );
    assert!(
        find(&store, "owner", Some(""), "\"heron\"*")
            .await
            .is_empty()
    );

    // A reader finds a file once it is shared, and never another owner's.
    assert!(find(&store, "reader", None, "\"heron\"*").await.is_empty());
    store
        .create_grant("owner".into(), notes.clone(), "reader".into())
        .await
        .unwrap();
    let shared = find(&store, "reader", None, "\"heron\"*").await;
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].0, notes);
    assert!(shared[0].1.contains("quiet heron"));

    // An expired file is gone at once; a deleted one leaves no text behind.
    store.expire_file_now(notes.clone()).await;
    assert!(find(&store, "owner", None, "\"heron\"*").await.is_empty());
    store.delete_expired(10).await.unwrap();
    store.delete_file("owner".into(), other).await.unwrap();
    assert_eq!(indexed_rows(&store).await, (1, 2));
    assert_eq!(find(&store, "stranger", None, "\"heron\"*").await.len(), 1);
}

#[tokio::test]
async fn text_of_replaced_content_never_matches() {
    let (_temp, store) = store().await;
    let id = stored(&store, "owner", "", "a.md").await;
    let old_blob = store.file_holding_blob_of(&id).await;
    index(&store, &id, Some("an old heron")).await;
    assert_eq!(find(&store, "owner", None, "\"heron\"*").await.len(), 1);

    assert_eq!(replacing(&store, "owner", "", "a.md", true).await, id);
    // Stale at once, before anything indexed the new content.
    assert!(find(&store, "owner", None, "\"heron\"*").await.is_empty());
    let stale = store.files_without_text(String::new(), 10).await.unwrap();
    assert_eq!(stale.len(), 1);
    assert_ne!(stale[0].blob_key, old_blob);
    // Text read from the old content is not recorded for the new.
    store
        .set_file_text(id.clone(), old_blob, Some("an old heron".into()))
        .await
        .unwrap();
    assert!(find(&store, "owner", None, "\"heron\"*").await.is_empty());
    index(&store, &id, Some("a new owl")).await;
    assert!(find(&store, "owner", None, "\"heron\"*").await.is_empty());
    assert_eq!(find(&store, "owner", None, "\"owl\"*").await.len(), 1);
    assert_eq!(indexed_rows(&store).await, (1, 1));
}

#[tokio::test]
async fn content_matches_page_like_a_listing() {
    let (_temp, store) = store().await;
    let mut ids = Vec::new();
    for n in 0..3 {
        let id = stored(&store, "owner", "", &format!("{n}.md")).await;
        index(&store, &id, Some("heron")).await;
        ids.push(id);
    }
    let page = |after: Option<StashCursor>| {
        store.search_text(
            "owner".into(),
            after,
            2,
            None,
            "\"heron\"*".into(),
            Reader::Person,
        )
    };
    let first = page(None).await.unwrap();
    assert_eq!(first.len(), 2);
    let last = &first[1].0;
    let rest = page(Some(StashCursor {
        created_at: last.created_at,
        id: last.file_id.clone(),
    }))
    .await
    .unwrap();
    assert_eq!(rest.len(), 1);
    let mut seen: Vec<_> = first
        .iter()
        .chain(&rest)
        .map(|(file, _)| file.file_id.clone())
        .collect();
    seen.sort();
    ids.sort();
    assert_eq!(seen, ids);
}

#[tokio::test]
async fn a_file_that_is_off_for_agents_is_found_only_by_people() {
    let (_temp, store) = store().await;
    let id = stored(&store, "owner", "", "a.md").await;
    index(&store, &id, Some("heron")).await;
    let off = MetadataMutation::SetAgentAccess { allowed: false };
    store
        .mutate_metadata("owner".into(), id, off)
        .await
        .unwrap();
    for (reader, found) in [(Reader::Agent, 0), (Reader::Person, 1)] {
        let files = store
            .search_text("owner".into(), None, 2, None, "\"heron\"*".into(), reader)
            .await
            .unwrap();
        assert_eq!(files.len(), found);
    }
}
