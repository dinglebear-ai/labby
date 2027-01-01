use super::*;
use crate::CodeModeCallerCapabilities;
use crate::artifacts::{CodeModeArtifactWrite, write_code_mode_artifact};

fn caller(sub: &str) -> CodeModeCaller {
    CodeModeCaller::Scoped {
        host_context: Default::default(),
        sub: Some(sub.into()),
        capabilities: CodeModeCallerCapabilities {
            can_read: true,
            can_execute: true,
            can_use_snippets: true,
            is_admin: true,
        },
    }
}

async fn fixture(store: &Path, sub: &str) -> CodeModeArtifactReceipt {
    let root = store.join(Ulid::new().to_string());
    let mut receipt = write_code_mode_artifact(
        &root,
        &CodeModeArtifactWrite {
            path: "report.json".into(),
            content: "{\"count\":3}".into(),
            content_type: Some("application/json".into()),
            encoding: None,
        },
        1024,
        &retention_owner(&caller(sub), &ToolScope::default(), &root),
    )
    .await
    .expect("write fixture");
    enroll(
        &root,
        &mut receipt,
        &caller(sub),
        &ToolScope::default(),
        Made::Deliberately,
    )
    .await
    .expect("enroll fixture");
    receipt
}

#[tokio::test]
async fn artifact_access_owner_read_metadata_and_listing() {
    let temp = tempfile::tempdir().expect("tempdir");
    let receipt = fixture(temp.path(), "alice").await;
    let id = receipt.artifact_id.as_deref().expect("retrieval id");
    // Previously enrolled runs predate retention owner markers.
    let (root, _) = location(temp.path(), id).expect("stored artifact location");
    tokio::fs::remove_file(root.join(METADATA_DIR).join(retention_owner(
        &caller("alice"),
        &ToolScope::default(),
        &root,
    )))
    .await
    .unwrap();
    let params = json!({"artifact_id":id});
    let scope = ToolScope::default().read_only();
    let result = dispatch_at(
        temp.path(),
        "read_artifact",
        &params,
        &caller("alice"),
        &scope,
    )
    .await
    .expect("read across executions");
    assert_eq!(result["content"], "{\"count\":3}");
    assert!(result["metadata"].get("absolute_path").is_none());
    assert!(
        dispatch_at(
            temp.path(),
            "read_artifact",
            &params,
            &caller("bob"),
            &scope
        )
        .await
        .is_err()
    );
    let info = dispatch_at(
        temp.path(),
        "artifact_info",
        &params,
        &caller("alice"),
        &scope,
    )
    .await
    .expect("metadata");
    assert_eq!(info["bytes"], 11);
    let listed = dispatch_at(
        temp.path(),
        "list_artifacts",
        &json!({}),
        &caller("bob"),
        &scope,
    )
    .await
    .expect("list other caller");
    assert_eq!(listed["artifacts"], json!([]));
    let listed = dispatch_at(
        temp.path(),
        "list_artifacts",
        &json!({}),
        &caller("alice"),
        &scope,
    )
    .await
    .expect("list owner");
    assert_eq!(listed["artifacts"][0]["artifact_id"], id);
}

#[tokio::test]
async fn artifact_access_rejects_scopes_tampering_and_legacy_files() {
    let temp = tempfile::tempdir().expect("tempdir");
    let receipt = fixture(temp.path(), "alice").await;
    let id = receipt.artifact_id.expect("id");
    let params = json!({"artifact_id":id});
    let restricted = ToolScope::scoped_namespaces(vec!["team".into()], vec![]);
    assert!(
        dispatch_at(
            temp.path(),
            "read_artifact",
            &params,
            &caller("alice"),
            &restricted
        )
        .await
        .is_err()
    );
    let (root, _) = location(temp.path(), &id).expect("location");
    tokio::fs::write(root.join("report.json"), "corrupt")
        .await
        .expect("tamper fixture");
    assert!(
        dispatch_at(
            temp.path(),
            "read_artifact",
            &params,
            &caller("alice"),
            &ToolScope::default()
        )
        .await
        .is_err()
    );
    assert!(
        dispatch_at(
            temp.path(),
            "read_artifact",
            &json!({"artifact_id":"../../etc/passwd"}),
            &caller("alice"),
            &ToolScope::default()
        )
        .await
        .is_err()
    );
    tokio::fs::remove_dir_all(root)
        .await
        .expect("simulate pruning");
    assert!(
        dispatch_at(
            temp.path(),
            "artifact_info",
            &params,
            &caller("alice"),
            &ToolScope::default()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn artifact_access_pages_owner_records_without_duplicates() {
    let temp = tempfile::tempdir().expect("tempdir");
    fixture(temp.path(), "alice").await;
    fixture(temp.path(), "bob").await;
    fixture(temp.path(), "alice").await;
    let scope = ToolScope::default();
    let first = dispatch_at(
        temp.path(),
        "list_artifacts",
        &json!({"limit":1}),
        &caller("alice"),
        &scope,
    )
    .await
    .expect("first");
    assert!(first["next_cursor"].is_string());
    let second = dispatch_at(
        temp.path(),
        "list_artifacts",
        &json!({"limit":1,"cursor":first["next_cursor"]}),
        &caller("alice"),
        &scope,
    )
    .await
    .expect("second");
    assert_ne!(
        first["artifacts"][0]["artifact_id"],
        second["artifacts"][0]["artifact_id"]
    );
    assert!(second["next_cursor"].is_null());
}

#[tokio::test]
async fn artifact_access_chunks_preserve_utf8_and_reject_reserved_paths() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join(Ulid::new().to_string());
    let scope = ToolScope::default();
    let mut receipt = write_code_mode_artifact(
        &root,
        &CodeModeArtifactWrite {
            path: "unicode.txt".into(),
            content: "aéz".into(),
            content_type: None,
            encoding: None,
        },
        1024,
        "fixture-owner",
    )
    .await
    .expect("write unicode");
    enroll(
        &root,
        &mut receipt,
        &caller("alice"),
        &scope,
        Made::Deliberately,
    )
    .await
    .expect("enroll");
    let id = receipt.artifact_id.expect("id");
    let first = dispatch_at(
        temp.path(),
        "read_artifact",
        &json!({"artifact_id":id,"length":2}),
        &caller("alice"),
        &scope,
    )
    .await
    .expect("first chunk");
    assert_eq!(first["content"], "a");
    assert_eq!(first["next_offset"], 1);
    let second = dispatch_at(
        temp.path(),
        "read_artifact",
        &json!({"artifact_id":id,"offset":1,"length":3}),
        &caller("alice"),
        &scope,
    )
    .await
    .expect("second chunk");
    assert_eq!(second["content"], "éz");
    assert_eq!(second["done"], true);
    assert!(
        dispatch_at(
            temp.path(),
            "read_artifact",
            &json!({"artifact_id":id,"offset":2}),
            &caller("alice"),
            &scope
        )
        .await
        .is_err()
    );
    assert!(
        write_code_mode_artifact(
            &root,
            &CodeModeArtifactWrite {
                path: format!("{METADATA_DIR}/forged.json"),
                content: "fake".into(),
                content_type: None,
                encoding: None,
            },
            1024,
            "fixture-owner"
        )
        .await
        .is_err()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn artifact_access_cached_pages_recheck_owner_and_same_size_changes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let receipt = fixture(temp.path(), "alice").await;
    let id = receipt.artifact_id.expect("id");
    let (root, _) = location(temp.path(), &id).expect("location");
    let file = root.join("report.json");
    let params = json!({"artifact_id":id,"length":2});
    for _ in 0..2 {
        dispatch_at(
            temp.path(),
            "read_artifact",
            &params,
            &caller("alice"),
            &ToolScope::default(),
        )
        .await
        .expect("cached page");
    }
    assert_eq!(
        cache::verification_count(&file),
        1,
        "second page must not reread/hash the whole file"
    );
    assert!(
        dispatch_at(
            temp.path(),
            "read_artifact",
            &params,
            &caller("bob"),
            &ToolScope::default()
        )
        .await
        .is_err()
    );
    // Same size and inode: change time must invalidate the verified byte cache.
    tokio::fs::write(&file, "{\"count\":9}")
        .await
        .expect("same-size mutation");
    assert!(
        dispatch_at(
            temp.path(),
            "read_artifact",
            &params,
            &caller("alice"),
            &ToolScope::default()
        )
        .await
        .is_err()
    );
    assert_eq!(cache::verification_count(&file), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn artifact_access_cached_pages_reject_replacement_and_symlink() {
    let temp = tempfile::tempdir().expect("tempdir");
    let receipt = fixture(temp.path(), "alice").await;
    let id = receipt.artifact_id.expect("id");
    let (root, _) = location(temp.path(), &id).expect("location");
    let file = root.join("report.json");
    let params = json!({"artifact_id":id});
    dispatch_at(
        temp.path(),
        "read_artifact",
        &params,
        &caller("alice"),
        &ToolScope::default(),
    )
    .await
    .expect("warm");
    let replacement = root.join("replacement");
    tokio::fs::write(&replacement, "{\"count\":8}")
        .await
        .expect("replacement");
    tokio::fs::rename(&replacement, &file)
        .await
        .expect("replace inode");
    assert!(
        dispatch_at(
            temp.path(),
            "read_artifact",
            &params,
            &caller("alice"),
            &ToolScope::default()
        )
        .await
        .is_err()
    );
    tokio::fs::remove_file(&file).await.expect("remove");
    let outside = temp.path().join("outside");
    tokio::fs::write(&outside, "{\"count\":3}")
        .await
        .expect("outside");
    std::os::unix::fs::symlink(outside, &file).expect("symlink");
    assert!(
        dispatch_at(
            temp.path(),
            "read_artifact",
            &params,
            &caller("alice"),
            &ToolScope::default()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn artifact_access_listing_skips_deleted_rows_and_enrollment_invalidates_snapshot() {
    let temp = tempfile::tempdir().expect("tempdir");
    let first = fixture(temp.path(), "alice").await.artifact_id.expect("id");
    let params = json!({"limit":1});
    dispatch_at(
        temp.path(),
        "list_artifacts",
        &params,
        &caller("alice"),
        &ToolScope::default(),
    )
    .await
    .expect("warm snapshot");
    let (root, _) = location(temp.path(), &first).expect("location");
    tokio::fs::remove_dir_all(root).await.expect("prune");
    let empty = dispatch_at(
        temp.path(),
        "list_artifacts",
        &params,
        &caller("alice"),
        &ToolScope::default(),
    )
    .await
    .expect("deleted row skipped");
    assert_eq!(empty["artifacts"], json!([]));
    let new = fixture(temp.path(), "alice")
        .await
        .artifact_id
        .expect("new id");
    let listed = dispatch_at(
        temp.path(),
        "list_artifacts",
        &params,
        &caller("alice"),
        &ToolScope::default(),
    )
    .await
    .expect("enrollment invalidates");
    assert_eq!(listed["artifacts"][0]["artifact_id"], new);
}

#[tokio::test]
async fn listing_reports_omitted_runs_and_receipts() {
    let store = tempfile::tempdir().unwrap();
    let metadata = store
        .path()
        .join(Ulid::new().to_string())
        .join(METADATA_DIR);
    std::fs::create_dir_all(&metadata).unwrap();
    for index in 0..1001 {
        std::fs::write(metadata.join(format!("{index}.json")), b"{}").unwrap();
    }
    assert!(scan_listing(store.path()).await.unwrap().incomplete);
    let other_store = tempfile::tempdir().unwrap();
    for index in 0..1001 {
        run_with(other_store.path(), index, &["a.json"]);
    }
    assert!(scan_listing(other_store.path()).await.unwrap().incomplete);
}

fn run_with(store: &Path, run: u128, names: &[&str]) {
    let metadata = store.join(Ulid::from(run).to_string()).join(METADATA_DIR);
    std::fs::create_dir_all(&metadata).unwrap();
    for name in names {
        std::fs::write(metadata.join(name), b"{}").unwrap();
    }
}

#[tokio::test]
async fn runs_of_automatic_copies_do_not_push_others_out_of_the_listing() {
    let store = tempfile::tempdir().unwrap();
    let owner = "a".repeat(64);
    let copy = format!("a{AUTOMATIC_ENDING}");
    run_with(store.path(), 0, &["a.json", &owner]);
    run_with(store.path(), 1, &["a.json", &owner, DELIBERATE_MARKER]);
    for run in 2..1003 {
        run_with(store.path(), run, &["a.json", &copy, &owner]);
    }
    let listing = scan_listing(store.path()).await.unwrap();
    assert_eq!(listing.owners[&owner].deliberate.len(), 2);
    assert_eq!(listing.owners[&owner].automatic.len(), 1000);
    assert!(!listing.incomplete && listing.automatic_incomplete);
}

#[path = "artifact_access_owner_tests.rs"]
mod owner;

#[tokio::test]
async fn automatic_copies_are_listed_only_when_asked_for() {
    let temp = tempfile::tempdir().expect("tempdir");
    let saved = fixture(temp.path(), "alice").await.artifact_id.unwrap();
    let root = temp.path().join(Ulid::new().to_string());
    let scope = ToolScope::default();
    let copy = crate::response_artifacts::preserve(
        &root,
        "automatic/result.json".into(),
        &json!([1, 2]),
        &caller("alice"),
        &scope,
    )
    .await
    .expect("an automatic copy")
    .artifact_id
    .unwrap();
    let list = async |params: Value| {
        dispatch_at(
            temp.path(),
            "list_artifacts",
            &params,
            &caller("alice"),
            &scope,
        )
        .await
        .expect("a list")
    };
    let listed = list(json!({})).await;
    let rows = listed["artifacts"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{listed}");
    assert_eq!(rows[0]["artifact_id"], json!(saved));
    assert!(rows[0].get("automatic").is_none());

    let first = list(json!({"include_automatic": true, "limit": 1})).await;
    let cursor = first["next_cursor"].as_str().expect("a next page");
    let second = list(json!({"include_automatic": true, "cursor": cursor})).await;
    let rows: Vec<&Value> = [&first, &second]
        .iter()
        .flat_map(|page| page["artifacts"].as_array().unwrap())
        .collect();
    let mut found: Vec<(&str, bool)> = rows
        .iter()
        .map(|row| {
            let id = row["artifact_id"].as_str().unwrap();
            (id, row.get("automatic") == Some(&json!(true)))
        })
        .collect();
    found.sort_unstable();
    let mut expected = [(saved.as_str(), false), (copy.as_str(), true)];
    expected.sort_unstable();
    assert_eq!(found, expected);

    // It can be read by its ID all the same.
    let read = dispatch_at(
        temp.path(),
        "read_artifact",
        &json!({"artifact_id": copy}),
        &caller("alice"),
        &scope,
    )
    .await;
    assert_eq!(read.unwrap()["content"], "[1,2]");
}
