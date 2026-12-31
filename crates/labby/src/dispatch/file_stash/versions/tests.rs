//! Saving over a file with `replace`, through the same door every caller uses.

use super::*;

async fn fixture() -> (FileStashService, Arc<FileStashRuntime>, tempfile::TempDir) {
    use std::os::unix::fs::PermissionsExt as _;
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let runtime = Arc::new(FileStashRuntime::initialize(temp.path().join("stash")).await);
    runtime.wait_for_recovery().await;
    let service = FileStashService::new(
        runtime.clone(),
        Arc::new(AccessRuntime::blocked_unavailable()),
        50,
        128,
    );
    (service, runtime, temp)
}

async fn call(
    service: &FileStashService,
    owner: &PrincipalId,
    action: &str,
    params: Value,
) -> Result<Value, ToolError> {
    let allow = async { Ok::<(), ToolError>(()) };
    dispatch_with_final_check(service, owner, "mcp", action, params, None, allow).await
}

/// The same call when the caller's authority is gone by the time it is checked.
async fn refused(
    service: &FileStashService,
    owner: &PrincipalId,
    action: &str,
    params: Value,
) -> ToolError {
    let deny = async { Err::<(), _>(service_error("not_found", "authority revoked")) };
    dispatch_with_final_check(service, owner, "mcp", action, params, None, deny)
        .await
        .unwrap_err()
}

async fn text(service: &FileStashService, reader: &PrincipalId, file: &Value) -> String {
    service
        .read_text(reader, file["uri"].as_str().unwrap(), None)
        .await
        .unwrap()
        .content
}

fn blobs_on_disk(temp: &tempfile::TempDir) -> usize {
    std::fs::read_dir(temp.path().join("stash/blobs"))
        .unwrap()
        .count()
}

/// The versions before the newest one, newest first.
async fn versions_of(service: &FileStashService, owner: &PrincipalId, file: &Value) -> Vec<Value> {
    let all = call(
        service,
        owner,
        "stash.versions",
        serde_json::json!({"file_id": file["file_id"]}),
    )
    .await
    .unwrap();
    all.as_array().unwrap()[1..].to_vec()
}

#[tokio::test]
async fn a_replace_keeps_the_uri_and_grants_and_an_older_copy_that_can_come_back() {
    let (service, runtime, temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let reader = PrincipalId::for_test("reader");
    let save = |content: &str, replace: Value| {
        call(
            &service,
            &owner,
            "stash.save_text",
            serde_json::json!({"filename":"plan.md","folder":"work","content":content,"replace":replace}),
        )
    };
    let first = save("one", Value::Null).await.unwrap_err();
    assert_eq!(first.kind(), "invalid_param");
    let first = save("one", false.into()).await.unwrap();
    assert_eq!(first["version_count"], 0);
    service
        .create_grant_validated(&owner, first["file_id"].as_str().unwrap(), &reader)
        .await
        .unwrap();
    assert_eq!(
        save("two!!", false.into()).await.unwrap_err().kind(),
        "conflict"
    );

    let second = save("two!!", true.into()).await.unwrap();
    assert_eq!(second["file_id"], first["file_id"]);
    assert_eq!(second["uri"], first["uri"]);
    assert_eq!(second["created_at"], first["created_at"]);
    assert_eq!(second["size_bytes"], 5);
    assert_eq!(second["version_count"], 1);
    assert_eq!(text(&service, &owner, &first).await, "two!!");
    assert_eq!(text(&service, &reader, &first).await, "two!!");
    let stats = service.stats(&owner).await.unwrap();
    assert_eq!(
        (stats.owned_committed_bytes, stats.owned_file_count),
        (8, 1)
    );

    // The history is the owner's alone.
    let older = versions_of(&service, &owner, &first).await;
    assert_eq!(older.len(), 1);
    assert_eq!(older[0]["size_bytes"], 3);
    assert_eq!(older[0]["content_type"], "text/markdown");
    assert!(older[0]["created_at"].is_i64());
    let listed = serde_json::json!({"file_id": first["file_id"]});
    assert_eq!(
        call(&service, &reader, "stash.versions", listed.clone())
            .await
            .unwrap_err()
            .kind(),
        "not_found"
    );
    assert_eq!(
        call(&service, &reader, "stash.metadata", listed)
            .await
            .unwrap()["version_count"],
        0
    );

    // Bringing the older copy back swaps the two.
    let restore = serde_json::json!({"file_id": first["file_id"], "version": older[0]["version"]});
    assert_eq!(
        call(&service, &reader, "stash.restore_version", restore.clone())
            .await
            .unwrap_err()
            .kind(),
        "not_found"
    );
    assert_eq!(
        refused(&service, &owner, "stash.restore_version", restore.clone())
            .await
            .kind(),
        "not_found"
    );
    assert_eq!(text(&service, &owner, &first).await, "two!!");
    let restored = call(&service, &owner, "stash.restore_version", restore)
        .await
        .unwrap();
    assert_eq!(restored["file_id"], first["file_id"]);
    assert_eq!(restored["size_bytes"], 3);
    assert_eq!(restored["version_count"], 1);
    assert_eq!(text(&service, &reader, &first).await, "one");
    let older = versions_of(&service, &owner, &first).await;
    assert_eq!(older.len(), 1);
    assert_eq!(older[0]["size_bytes"], 5);

    // A person is told that the older copy goes with the file.
    let question = service
        .delete_question(&owner, serde_json::json!({"file_id": first["file_id"]}))
        .await
        .unwrap();
    assert_eq!(
        question.text,
        "Delete \"plan.md\" (3 bytes) in the stash folder \"work\" and its older copy? This can't be undone."
    );
    assert_eq!(blobs_on_disk(&temp), 2);
    let deleted = call(&service, &owner, "stash.delete", question.params)
        .await
        .unwrap();
    assert_eq!(deleted["deleted_count"], 1);
    assert_eq!(blobs_on_disk(&temp), 0);
    assert_eq!(
        service.stats(&owner).await.unwrap().owned_committed_bytes,
        0
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn ten_versions_are_kept_and_the_scrub_leaves_them_alone() {
    let (service, runtime, temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let data = |n: usize| {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(vec![0xff_u8; n])
    };
    let mut file = Value::Null;
    for n in 1..=12 {
        file = call(
            &service,
            &owner,
            "stash.save_file",
            serde_json::json!({"filename":"shot.png","data":data(n),"replace":true}),
        )
        .await
        .unwrap();
    }
    assert_eq!(file["size_bytes"], 12);
    assert_eq!(file["version_count"], 9);
    let older = versions_of(&service, &owner, &file).await;
    assert_eq!(
        older
            .iter()
            .map(|version| version["size_bytes"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [11, 10, 9, 8, 7, 6, 5, 4, 3]
    );
    // The blobs of the first two saves went with their rows.
    assert_eq!(blobs_on_disk(&temp), 10);
    let blobs = runtime.blob_store().await.unwrap();
    blobs
        .scrub_integrity(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(blobs_on_disk(&temp), 10);
    assert_eq!(
        service.stats(&owner).await.unwrap().owned_committed_bytes,
        (3..=12).sum::<u64>()
    );
    // Every kept copy can still be read after it is restored.
    let oldest = older.last().unwrap();
    let restored = call(
        &service,
        &owner,
        "stash.restore_version",
        serde_json::json!({"file_id": file["file_id"], "version": oldest["version"]}),
    )
    .await
    .unwrap();
    assert_eq!(restored["size_bytes"], 3);
    let (_, mut blob) = service
        .open_download(&owner, file["file_id"].as_str().unwrap(), true)
        .await
        .unwrap();
    let mut read = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut blob, &mut read)
        .await
        .unwrap();
    assert_eq!(read, [0xff, 0xff, 0xff]);
    runtime.shutdown().await;
}

#[tokio::test]
async fn a_replace_in_another_folder_is_an_ordinary_save() {
    let (service, runtime, _temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let save = |folder: &str| {
        call(
            &service,
            &owner,
            "stash.save_text",
            serde_json::json!({"filename":"plan.md","folder":folder,"content":folder,"replace":true}),
        )
    };
    let one = save("one").await.unwrap();
    let two = save("two").await.unwrap();
    assert_ne!(one["file_id"], two["file_id"]);
    assert_eq!(one["version_count"], 0);
    assert_eq!(two["version_count"], 0);
    assert_eq!(text(&service, &owner, &one).await, "one");
    assert_eq!(service.stats(&owner).await.unwrap().owned_file_count, 2);
    runtime.shutdown().await;
}

#[tokio::test]
async fn a_refused_replace_gives_the_file_back_what_it_held() {
    let (service, runtime, temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let params = |content: &str| serde_json::json!({"filename":"plan.md","content":content,"replace":true,"saved_by":content});
    let kept = call(&service, &owner, "stash.save_text", params("kept"))
        .await
        .unwrap();
    assert_eq!(
        refused(&service, &owner, "stash.save_text", params("refused!"))
            .await
            .kind(),
        "not_found"
    );
    let id = kept["file_id"].as_str().unwrap();
    let after = serde_json::to_value(service.metadata(&owner, id).await.unwrap()).unwrap();
    assert_eq!(after, kept);
    assert_eq!(text(&service, &owner, &kept).await, "kept");
    assert_eq!(versions_of(&service, &owner, &kept).await.len(), 0);
    assert_eq!(blobs_on_disk(&temp), 1);
    assert_eq!(
        service.stats(&owner).await.unwrap().owned_committed_bytes,
        4
    );

    // A refused save of a new name still leaves nothing behind.
    let other = serde_json::json!({"filename":"new.md","content":"new","replace":true});
    refused(&service, &owner, "stash.save_text", other).await;
    assert_eq!(blobs_on_disk(&temp), 1);
    assert_eq!(service.stats(&owner).await.unwrap().owned_file_count, 1);
    runtime.shutdown().await;
}

#[tokio::test]
async fn saving_a_name_again_keeps_the_older_copy_without_being_told_to() {
    let (service, runtime, temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let save = |content: &str| {
        call(
            &service,
            &owner,
            "stash.save_text",
            serde_json::json!({"filename":"plan.md","folder":"work","content":content}),
        )
    };
    let first = save("one").await.unwrap();
    let second = save("two!!").await.unwrap();
    assert_eq!(second["file_id"], first["file_id"]);
    assert_eq!(
        (&second["version_count"], &second["size_bytes"]),
        (&1.into(), &5.into())
    );
    runtime.shutdown().await;
    drop(temp);
}

#[tokio::test]
async fn a_restored_version_brings_back_whether_the_file_expires() {
    let (service, _runtime, _temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let save = |content: &str, seconds: Option<u64>| {
        let mut params = serde_json::json!({"filename":"plan.md","content":content});
        if let Some(seconds) = seconds {
            params["expires_in_seconds"] = seconds.into();
        }
        call(&service, &owner, "stash.save_text", params)
    };
    let restore = |file: &Value, version: i64| {
        call(
            &service,
            &owner,
            "stash.restore_version",
            serde_json::json!({"file_id": file["file_id"], "version": version}),
        )
    };
    let kept = save("kept", None).await.unwrap();
    assert_eq!(kept["expires_at"], Value::Null);
    let soon = save("soon", Some(60)).await.unwrap()["expires_at"]
        .as_i64()
        .unwrap();
    let later = save("later", Some(3600)).await.unwrap();
    let later = later["expires_at"].as_i64().unwrap();
    assert!(soon < later);

    // Going back to a version never makes the file go sooner.
    let restored = restore(&kept, 2).await.unwrap();
    assert_eq!(restored["expires_at"], later);
    let restored = restore(&kept, 1).await.unwrap();
    assert_eq!(text(&service, &owner, &kept).await, "kept");
    assert_eq!(restored["expires_at"], Value::Null);
}
