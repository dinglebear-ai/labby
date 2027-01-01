//! What was saved on purpose outlasts automatic copies.

use super::*;

fn save_on_purpose(run: &Path) {
    let metadata = run.join(crate::artifact_access::METADATA_DIR);
    std::fs::write(metadata.join(crate::artifact_access::DELIBERATE_MARKER), []).unwrap();
}

#[tokio::test]
async fn automatic_copies_go_before_what_was_saved_on_purpose() {
    let dir = tempfile::tempdir().unwrap();
    let (saved, newer) = ordered_runs(dir.path());
    for path in [&saved, &newer] {
        mark_run(path, "fixture-owner");
        std::fs::write(path.join("payload"), b"123").unwrap();
    }
    save_on_purpose(&saved);
    let _reservation = lock_store(dir.path()).await.unwrap();
    // One run of each kind may stay, so neither counts against the other.
    let prune = async |bytes: Option<u64>| {
        let usage = usage(dir.path(), true).await.unwrap();
        crate::artifacts::prune_artifact_runs_locked(
            dir.path(),
            1,
            bytes.map(|bytes| (bytes, &usage.runs)),
            &Default::default(),
            "fixture-owner",
            None,
        )
        .await;
    };
    prune(None).await;
    assert!(saved.exists() && newer.exists());
    // With room for one, the older one that was saved on purpose stays.
    prune(Some(3)).await;
    assert!(saved.exists() && !newer.exists());

    let copy = run(dir.path());
    mark_run(&copy, "fixture-owner");
    std::fs::write(copy.join("payload"), b"123").unwrap();
    reclaim_inactive(dir.path(), 3, &Default::default(), "fixture-owner")
        .await
        .unwrap();
    assert!(saved.exists() && !copy.exists());
}

#[tokio::test]
async fn what_was_saved_before_runs_were_marked_is_not_taken_for_a_copy() {
    let dir = tempfile::tempdir().unwrap();
    let (saved, newer) = ordered_runs(dir.path());
    for path in [&saved, &newer] {
        mark_run(path, "fixture-owner");
        let metadata = path.join(crate::artifact_access::METADATA_DIR);
        std::fs::write(metadata.join("a.json"), b"{}").unwrap();
    }
    let metadata = newer.join(crate::artifact_access::METADATA_DIR);
    let copy = format!("a{}", crate::artifact_access::AUTOMATIC_ENDING);
    std::fs::write(metadata.join(copy), []).unwrap();
    let name = |path: &Path| path.file_name().unwrap().to_str().unwrap().to_owned();
    let runs = vec![name(&saved), name(&newer)];
    assert_eq!(
        crate::artifacts::by_intent(dir.path(), runs).await,
        (vec![name(&saved)], vec![name(&newer)])
    );
}
