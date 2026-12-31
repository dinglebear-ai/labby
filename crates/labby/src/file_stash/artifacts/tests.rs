use super::*;
use crate::file_stash::store::{FILE_OVERHEAD_BYTES, UploadKind, UploadLimits};
use crate::file_stash::{FileStashRuntime, PrincipalId, Reader};
use std::os::unix::fs::PermissionsExt as _;
use tokio_util::sync::CancellationToken;

fn new(id: &str, content: &str) -> NewArtifact {
    NewArtifact {
        artifact_id: id.into(),
        title: format!("Title of {content}"),
        agent: "claude".into(),
        session: "ahp-session:/s".into(),
        chat: "ahp-chat:/c".into(),
        digest: content.into(),
    }
}

async fn runtime(temp: &tempfile::TempDir) -> FileStashRuntime {
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().canonicalize().unwrap().join("stash");
    let runtime = FileStashRuntime::initialize(root).await;
    runtime.wait_for_recovery().await;
    runtime
}

async fn save(runtime: &FileStashRuntime, id: &str, name: &str, content: &str) -> String {
    let blobs = runtime.blob_store().await.unwrap();
    let owner = PrincipalId::for_test("owner");
    let size = content.len() as u64;
    let (reservation, admission) = blobs
        .reserve_artifact(
            &owner,
            name.into(),
            "text/html".into(),
            new(id, content),
            size,
        )
        .await
        .unwrap();
    blobs
        .write_reserved(
            reservation,
            admission,
            content.as_bytes(),
            CancellationToken::new(),
        )
        .await
        .unwrap()
}

fn stored(temp: &tempfile::TempDir) -> usize {
    std::fs::read_dir(temp.path().join("stash/blobs"))
        .unwrap()
        .count()
}

#[tokio::test]
async fn versions_stay_under_one_item_and_the_oldest_goes() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime(&temp).await;
    let store = runtime.store().await.unwrap();
    let first = save(&runtime, "one", "report.html", "0").await;
    for version in 1..12 {
        let content = "x".repeat(version);
        assert_eq!(save(&runtime, "one", "report.html", &content).await, first);
    }
    let file = store
        .authorized_file("owner".into(), first.clone())
        .await
        .unwrap();
    assert_eq!(
        (file.display_name.as_str(), file.size_bytes),
        ("report.html", 11)
    );
    assert_eq!(file.artifact.unwrap().version, 12);
    let versions = store
        .versions("owner".into(), first.clone(), Reader::Person)
        .await
        .unwrap();
    let numbers: Vec<i64> = versions.iter().map(|one| one.version).collect();
    assert_eq!(numbers, (3..=12).rev().collect::<Vec<_>>());
    assert_eq!(stored(&temp), 10);
    let usage = store.usage("owner".into()).await.unwrap();
    assert_eq!(usage.committed_bytes, (2..12).sum::<u64>());
    assert_eq!((usage.live_files, usage.reserved_bytes), (1, 0));

    // Deleting the item deletes them all.
    let keys = store.delete_file("owner".into(), first).await.unwrap();
    runtime.blob_store().await.unwrap().remove_blobs(keys).await;
    assert_eq!(stored(&temp), 0);
    assert_eq!(
        store.usage("owner".into()).await.unwrap().committed_bytes,
        0
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn another_artifact_of_the_same_name_is_another_item() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime(&temp).await;
    let store = runtime.store().await.unwrap();
    let mut names = Vec::new();
    for id in ["one", "two", "three"] {
        let file = save(&runtime, id, "Plan.a2ui.json", id).await;
        let file = store.authorized_file("owner".into(), file).await.unwrap();
        assert_eq!(file.folder, FOLDER);
        names.push(file.display_name);
    }
    assert_eq!(
        names,
        ["Plan.a2ui.json", "Plan (2).a2ui.json", "Plan (3).a2ui.json"]
    );
    runtime.shutdown().await;
}

#[test]
fn a_numbered_name_fits() {
    let long = "é".repeat(127);
    for name in [long.as_str(), &format!("a.{long}"), ".hidden"] {
        let numbered = numbered(name, 12);
        assert!(numbered.len() <= MAX_NAME_BYTES, "{numbered}");
        assert!(numbered.contains(" (12)"), "{numbered}");
    }
}

/// The scrub after a restart keeps the older versions, and a version whose bytes
/// were written before the stop becomes the newest one.
#[tokio::test]
async fn a_restart_keeps_versions_and_finishes_the_one_that_was_written() {
    let temp = tempfile::tempdir().unwrap();
    let before = runtime(&temp).await;
    let item = save(&before, "one", "a.html", "first").await;
    save(&before, "one", "a.html", "second").await;
    before.shutdown().await;
    let root = temp.path().canonicalize().unwrap().join("stash");
    let blob = "01J00000000000000000000009";
    std::fs::write(root.join("blobs").join(blob), "third").unwrap();
    std::fs::set_permissions(
        root.join("blobs").join(blob),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let database = Connection::open(root.join("metadata.sqlite3")).unwrap();
    database
        .execute_batch(&format!(
            "INSERT INTO pending_uploads(upload_id,owner_principal_id,display_name,collision_key,reserved_bytes,state,expires_at,created_at,updated_at,folder,content_type) VALUES('{blob}','owner','a.html','pending',5,'blob_published',9999999999,1,1,'artifacts','text/html');
             INSERT INTO pending_artifacts VALUES('{blob}','one','Third','claude','ahp-session:/s','ahp-chat:/c','third');"
        ))
        .unwrap();
    drop(database);

    let after = runtime(&temp).await;
    let store = after.store().await.unwrap();
    let file = store
        .authorized_file("owner".into(), item.clone())
        .await
        .unwrap();
    assert_eq!(file.blob_key, blob);
    let artifact = file.artifact.unwrap();
    assert_eq!((artifact.version, artifact.title.as_str()), (3, "Third"));
    let blobs = after.blob_store().await.unwrap();
    blobs
        .scrub_integrity(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(stored(&temp), 3);
    after.shutdown().await;
}

/// Another version is no other file, so only the bytes can refuse it. Those of
/// the versions kept beside the newest one count, and so does their overhead.
#[tokio::test]
async fn a_full_stash_still_takes_versions() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = runtime(&temp).await;
    save(&runtime, "one", "a.html", "first").await;
    let store = runtime.store().await.unwrap();
    let reserve = |id: &str, bytes: u64, file_overhead: u64| {
        let key = pending_name_key(id);
        store.reserve_upload_within(
            "owner".into(),
            "a.html".into(),
            key,
            bytes,
            i64::MAX,
            UploadLimits {
                principal_quota: 100,
                instance_quota: 1_000,
                file_overhead,
                max_live_files: Some(1),
                max_instance_live_files: Some(1),
                disk: None,
            },
            UploadKind::Artifact(id.into()),
        )
    };
    for (id, bytes) in [("two", 1), ("one", 96)] {
        let refused = reserve(id, bytes, 0).await;
        assert!(matches!(refused, Err(FileStashStoreError::QuotaExceeded)));
    }
    // "first" and "2nd" are 8 bytes, with two times the overhead.
    save(&runtime, "one", "a.html", "2nd").await;
    let usage = store.usage("owner".into()).await.unwrap();
    assert_eq!((usage.live_files, usage.kept_versions), (1, 1));
    assert_eq!(usage.charged_bytes(), 8 + 2 * FILE_OVERHEAD_BYTES);
    let refused = reserve("one", 73, 10).await;
    assert!(matches!(refused, Err(FileStashStoreError::QuotaExceeded)));
    reserve("one", 72, 10).await.unwrap();
    runtime.shutdown().await;
}
