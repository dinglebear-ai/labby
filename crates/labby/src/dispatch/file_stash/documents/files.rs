//! Files, temporary files, pictures, and deletes that cover several files.

use super::*;
#[cfg(target_os = "linux")]
use crate::file_stash::{LinkTarget, StashLink};

#[cfg(target_os = "linux")]
async fn call(
    service: &FileStashService,
    owner: &PrincipalId,
    action: &str,
    params: Value,
) -> Result<Value, ToolError> {
    let allow = async { Ok::<(), ToolError>(()) };
    dispatch_with_final_check(service, owner, "mcp", action, params, None, allow).await
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_picture_is_saved_as_it_is_with_its_own_type() {
    let (service, runtime, _temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let png = [0x89, b'P', b'N', b'G', 0xff, 0x00];
    let data = base64::engine::general_purpose::STANDARD.encode(png);
    let save = |params: Value| call(&service, &owner, "stash.save_file", params);
    let saved = save(serde_json::json!({
        "filename":"ta.png","folder":"triage","data":data,"expires_in_seconds":3600
    }))
    .await
    .unwrap();
    assert_eq!(saved["content_type"], "image/png");
    assert_eq!(saved["size_bytes"], 6);
    assert_eq!(
        saved["expires_at"].as_i64().unwrap(),
        saved["created_at"].as_i64().unwrap() + 3600
    );
    let id = saved["file_id"].as_str().unwrap();
    let (_, mut blob) = service.open_download(&owner, id, true).await.unwrap();
    let mut read = Vec::new();
    blob.read_to_end(&mut read).await.unwrap();
    assert_eq!(read, png);

    // Only checked text becomes a document that can be paged through.
    for (name, content_type, bytes, stored) in [
        ("notes.md", None, &b"# Notes"[..], "text/markdown"),
        (
            "notes2.md",
            None,
            &b"\xff\xfe"[..],
            "application/octet-stream",
        ),
        ("raw", Some("text/plain"), &b"plain"[..], "text/plain"),
        ("odd", None, &b"x"[..], "application/octet-stream"),
        (
            "data",
            Some("Application/JSON; charset=utf-8"),
            &b"{}"[..],
            "application/json",
        ),
    ] {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        let mut params = serde_json::json!({"filename":name,"data":data});
        if let Some(content_type) = content_type {
            params["content_type"] = content_type.into();
        }
        let saved = save(params).await.unwrap();
        assert_eq!(saved["content_type"], stored, "{name}");
        assert!(saved.get("expires_at").is_none());
    }
    for (params, wrong) in [
        (
            serde_json::json!({"filename":"a.png","data":"not base64!"}),
            "data",
        ),
        (
            serde_json::json!({"filename":"a.png","data":data,"content_type":"png"}),
            "content_type",
        ),
        (
            serde_json::json!({"filename":"a.png","data":data,"expires_in_seconds":59}),
            "expires_in_seconds",
        ),
        (
            serde_json::json!({"filename":"a.png","artifact":"x:y"}),
            "artifact",
        ),
    ] {
        let error = save(params).await.unwrap_err();
        assert!(
            matches!(&error, ToolError::InvalidParam { param, .. } if param == wrong),
            "{wrong}: {error:?}"
        );
    }
    let rejected = dispatch_with_final_check(
        &service,
        &owner,
        "mcp",
        "stash.save_file",
        serde_json::json!({"filename":"late.png","data":data}),
        None,
        async { Err::<(), _>(service_error("not_found", "authority revoked")) },
    )
    .await;
    assert!(rejected.is_err());
    assert!(
        service
            .search(&owner, "late", None, None)
            .await
            .unwrap()
            .files
            .is_empty()
    );
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn temporary_files_and_their_bytes_go_by_themselves() {
    let (service, runtime, temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let saved = call(
        &service,
        &owner,
        "stash.save_text",
        serde_json::json!({"filename":"a.md","content":"brief","expires_in_seconds":60}),
    )
    .await
    .unwrap();
    let id = saved["file_id"].as_str().unwrap().to_owned();
    let blob = temp.path().join("stash/blobs").join(&id);
    assert!(blob.exists());
    let store = runtime.store().await.unwrap();
    let blobs = runtime.blob_store().await.unwrap();
    blobs.cleanup_expired().await.unwrap();
    assert!(blob.exists());
    store.expire_file_now(id.clone()).await;
    assert_eq!(
        service.metadata(&owner, &id).await.unwrap_err().kind(),
        "not_found"
    );
    blobs.cleanup_expired().await.unwrap();
    assert!(!blob.exists());
    assert_eq!(service.stats(&owner).await.unwrap().owned_file_count, 0);
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn files_in_a_temp_folder_go_after_a_week_unless_their_saver_said_otherwise() {
    let (service, runtime, _temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    for (name, folder, asked, lasts) in [
        ("a.md", "triage-temp", None, Some(604_800)),
        ("b.md", "vml/temp", None, Some(604_800)),
        ("c.md", "triage-temp", Some(3_600), Some(3_600)),
        ("d.md", "triage-temp", Some(31_536_000), Some(31_536_000)),
        ("e.md", "attempts", None, None),
    ] {
        let mut params = serde_json::json!({
            "filename":name,"folder":folder,"content":"x","saved_by":" triage "
        });
        if let Some(asked) = asked {
            params["expires_in_seconds"] = asked.into();
        }
        let saved = call(&service, &owner, "stash.save_text", params)
            .await
            .unwrap();
        let left = saved["expires_at"]
            .as_i64()
            .map(|at| at - saved["created_at"].as_i64().unwrap());
        assert_eq!(left, lasts, "{name}");
        assert_eq!(saved["saved_by"], "triage");
    }
    let stats = service.stats(&owner).await.unwrap();
    assert!(stats.quota_used_bytes > stats.owned_committed_bytes);
    assert_eq!(stats.quota_bytes, runtime.principal_quota_bytes());
    runtime.shutdown().await;
}

#[test]
fn a_saver_is_a_short_label_with_its_app() {
    let label = |named, app| saver(named, app).unwrap();
    assert_eq!(label(None, None), None);
    assert_eq!(label(Some(" "), Some("app")).as_deref(), Some("app"));
    let both = label(Some("triage"), Some("app"));
    assert_eq!(both.as_deref(), Some("triage (app)"));
    let long = "x".repeat(200);
    assert_eq!(label(Some(&long), Some("app")), Some(long.clone()));
    assert_eq!(label(None, Some("a\nb")), None);
    for wrong in ["a\nb".to_owned(), long + "x"] {
        assert_eq!(
            saver(Some(&wrong), None).unwrap_err().kind(),
            "invalid_param"
        );
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn only_a_real_picture_can_be_looked_at() {
    let (service, runtime, _temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    for (name, bytes, seen) in [
        // What a file is called or was said to be does not count.
        ("a.bin", &b"\x89PNG\r\n\x1a\n.."[..], Some("image/png")),
        ("b.jpg", &b"\xff\xd8\xff\xe0"[..], Some("image/jpeg")),
        ("c.gif", &b"GIF89a.."[..], Some("image/gif")),
        ("d.webp", &b"RIFF\0\0\0\0WEBPVP8 "[..], Some("image/webp")),
        ("e.png", &b"<svg/>"[..], None),
        ("f.png", &b""[..], None),
    ] {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        let params = serde_json::json!({"filename":name,"data":data});
        let saved = call(&service, &owner, "stash.save_file", params)
            .await
            .unwrap();
        let look = serde_json::json!({"file_id":saved["file_id"]});
        match (call(&service, &owner, "stash.view", look).await, seen) {
            (Ok(view), Some(seen)) => {
                assert_eq!(view["mime_type"], seen);
                assert_eq!(view["data"], data);
                assert_eq!(view["file"]["display_name"], name);
            }
            (Err(error), None) => assert_eq!(error.kind(), "invalid_param", "{name}"),
            (view, _) => panic!("{name}: {view:?}"),
        }
    }
    let big = [&b"\x89PNG\r\n\x1a\n"[..], &vec![0; 3_750_000]].concat();
    let filing = UploadMetadata::default();
    let big = service
        .save_bytes(&owner, "big.png", &big, None, filing)
        .await
        .unwrap();
    let look = serde_json::json!({"file_id":big.file_id});
    let refused = call(&service, &owner, "stash.view", look).await;
    assert_eq!(refused.unwrap_err().kind(), "quota_exceeded");
    let stranger = PrincipalId::for_test("stranger");
    let look = serde_json::json!({"file_id":big.file_id});
    let refused = call(&service, &stranger, "stash.view", look).await;
    assert_eq!(refused.unwrap_err().kind(), "not_found");
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn one_delete_covers_a_folder_or_a_list_and_nothing_else() {
    let (service, runtime, _temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let mut ids = Vec::new();
    for (name, folder) in [
        ("a.md", "triage"),
        ("b.md", "triage"),
        ("deep.md", "triage/keep"),
        ("c.md", "other"),
        ("d.md", "other"),
    ] {
        let file = service
            .save_text(&owner, name, name, None, Some(folder))
            .await
            .unwrap();
        ids.push(file.file_id);
    }
    let delete = |params: Value| call(&service, &owner, "stash.delete", params);
    for params in [
        serde_json::json!({}),
        serde_json::json!({"file_id":ids[0],"folder":"triage"}),
        serde_json::json!({"file_ids":[]}),
        serde_json::json!({"file_ids":[1]}),
        serde_json::json!({"file_ids":["short"]}),
    ] {
        assert_eq!(delete(params).await.unwrap_err().kind(), "invalid_param");
    }
    let unknown = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
    let error = delete(serde_json::json!({"file_ids":[ids[3], unknown]}))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "not_found");
    assert!(error.user_message().contains(unknown));
    assert!(!error.user_message().contains(&ids[3]));

    let question = service
        .delete_question(&owner, serde_json::json!({"folder":"triage"}))
        .await
        .unwrap();
    assert_eq!(
        question.text,
        "Delete 2 files (8 bytes) in the stash folder \"triage\": \"a.md\", \"b.md\"? This can't be undone."
    );
    // A file added after the question stays.
    service
        .save_text(&owner, "late.md", "late", None, Some("triage"))
        .await
        .unwrap();
    assert_eq!(
        delete(question.params).await.unwrap(),
        serde_json::json!({"deleted":true,"deleted_count":2})
    );
    let left = |folder: &'static str| {
        let (service, owner) = (&service, &owner);
        async move {
            let page = service
                .list_in_folder(owner, None, None, None, Some(folder))
                .await;
            page.unwrap().files.len()
        }
    };
    assert_eq!((left("triage").await, left("triage/keep").await), (1, 1));
    let gone = delete(serde_json::json!({"file_ids":[ids[3], ids[4], ids[3]]})).await;
    assert_eq!(gone.unwrap()["deleted_count"], 2);
    let gone = delete(serde_json::json!({"folder":"triage"})).await;
    assert_eq!(gone.unwrap()["deleted_count"], 1);
    let empty = delete(serde_json::json!({"folder":"triage"})).await;
    assert_eq!(empty.unwrap_err().kind(), "not_found");
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_page_size_that_is_too_large_is_told_the_most() {
    let (service, runtime, _temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    for action in ["stash.list", "stash.folders"] {
        let error = call(&service, &owner, action, serde_json::json!({"limit":200}))
            .await
            .unwrap_err();
        assert_eq!(error.user_message(), "must be from 1 to 50");
    }
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_folder_of_any_size_can_be_deleted_as_the_list_it_was_confirmed_as() {
    let (service, runtime, _temp) = fixture().await;
    let owner = PrincipalId::for_test("owner");
    let file = service
        .save_text(&owner, "a.md", "a", None, Some("triage"))
        .await
        .unwrap();
    // As many IDs as a very large folder pins; all of them name this file.
    let ids = vec![file.file_id; 10_001];
    let gone = call(
        &service,
        &owner,
        "stash.delete",
        serde_json::json!({"file_ids":ids}),
    )
    .await;
    assert_eq!(gone.unwrap()["deleted_count"], 1);
    runtime.shutdown().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_link_survives_a_moment_when_its_owner_cannot_be_checked() {
    // This fixture's access store is unavailable.
    let (service, runtime, _temp) = fixture().await;
    let store = runtime.store().await.unwrap();
    let link = StashLink {
        owner_principal_id: "owner".into(),
        target: LinkTarget::Upload {
            display_name: "a.png".into(),
            folder: String::new(),
            content_type: None,
            retain_seconds: None,
            saved_by: None,
            max_bytes: 1,
        },
        expires_at: i64::MAX,
    };
    let token = store.create_link(link).await.unwrap();
    let refused = service.take_link(&token).await.map(|_| ()).unwrap_err();
    assert_eq!(refused.kind(), "service_unavailable");
    service.find_link(&token).await.unwrap();
    runtime.shutdown().await;
}
