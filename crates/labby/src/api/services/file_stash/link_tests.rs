//! One-time links through the router, without anyone signed in.

use super::*;
use http_body_util::BodyExt as _;

async fn ask(router: &Router, action: &str, params: serde_json::Value) -> Response {
    let body = serde_json::json!({"action":action,"params":params}).to_string();
    router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/stash")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
}

/// Make a link as the signed-in owner; its path is what a stranger gets.
async fn link(router: &Router, action: &str, params: serde_json::Value) -> serde_json::Value {
    let made = ask(router, action, params).await;
    assert_eq!(made.status(), StatusCode::OK);
    serde_json::from_slice(&made.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

fn path(link: &serde_json::Value) -> String {
    let url = link["url"].as_str().unwrap();
    let path = url.strip_prefix("https://labby.example").unwrap();
    assert!(
        link["command"]
            .as_str()
            .unwrap()
            .ends_with(&format!("'{url}'"))
    );
    assert_eq!(
        crate::api::route_observability::loggable_request_path(path),
        "/stash-links/<token>"
    );
    path.to_owned()
}

async fn send(router: &Router, method: &str, path: &str, body: &[u8]) -> Response {
    router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::CONTENT_LENGTH, body.len())
                .body(Body::from(body.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn a_file_goes_up_and_down_without_signing_in_and_each_link_works_once() {
    let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
    let up = link(
        &router,
        "stash.upload_link",
        serde_json::json!({"filename":"shot.png","folder":"vml","expires_in_seconds":600,"saved_by":"triage"}),
    )
    .await;
    assert_eq!(up["method"], "PUT");
    let up = path(&up);
    let png = [0x89, b'P', 0xff, 0x00];
    // Nothing but an upload uses the link, and a failed one gives it back.
    assert_eq!(
        send(&router, "GET", &up, b"").await.status(),
        StatusCode::NOT_FOUND
    );
    let cut = router
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(&up)
                .header(header::CONTENT_LENGTH, 9)
                .body(Body::from(png.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cut.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let sent = send(&router, "PUT", &up, &png).await;
    assert_eq!(sent.status(), StatusCode::CREATED);
    let sent: serde_json::Value =
        serde_json::from_slice(&sent.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let id = sent["file_id"].as_str().unwrap();
    let address = format!("https://labby.example/stash/?file={id}");
    assert_eq!(sent["open_url"], address);
    let file = service.metadata(&principal, id).await.unwrap();
    assert_eq!(
        (file.display_name.as_str(), file.folder.as_str()),
        ("shot.png", "vml")
    );
    assert_eq!(file.content_type, "image/png");
    assert!(file.expires_at.is_some());
    assert_eq!(file.saved_by.as_deref(), Some("triage"));
    assert_eq!(
        send(&router, "PUT", &up, &png).await.status(),
        StatusCode::NOT_FOUND
    );

    let down = link(
        &router,
        "stash.download_link",
        serde_json::json!({"file_id":file.file_id}),
    )
    .await;
    assert_eq!(down["method"], "GET");
    let down = path(&down);
    let foreign = crate::access::AccessPrincipalId::for_test("someone-else");
    let shared = service
        .save_text(&foreign, "theirs.md", "theirs", None, None)
        .await
        .unwrap();
    service
        .create_grant_validated(&foreign, &shared.file_id, &principal)
        .await
        .unwrap();
    let passed_on = ask(
        &router,
        "stash.download_link",
        serde_json::json!({"file_id":shared.file_id}),
    )
    .await;
    assert_eq!(passed_on.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        send(&router, "PUT", &down, &png).await.status(),
        StatusCode::NOT_FOUND
    );
    let looked = send(&router, "HEAD", &down, b"").await;
    assert_eq!(looked.status(), StatusCode::METHOD_NOT_ALLOWED);
    let got = send(&router, "GET", &down, b"").await;
    assert_eq!(got.status(), StatusCode::OK);
    assert!(
        got.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains("filename=\"shot.png\"")
    );
    assert_eq!(got.headers()[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(
        got.into_body().collect().await.unwrap().to_bytes(),
        &png[..]
    );
    assert_eq!(
        send(&router, "GET", &down, b"").await.status(),
        StatusCode::NOT_FOUND
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn a_link_takes_no_more_than_it_was_made_for() {
    let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
    let up = link(
        &router,
        "stash.upload_link",
        serde_json::json!({"filename":"a.bin","max_bytes":3}),
    )
    .await;
    let up = path(&up);
    let much = send(&router, "PUT", &up, b"four").await;
    assert_ne!(much.status(), StatusCode::CREATED);
    assert_eq!(service.stats(&principal).await.unwrap().owned_file_count, 0);
    assert_eq!(
        send(&router, "PUT", &up, b"abc").await.status(),
        StatusCode::CREATED
    );

    // A name that is taken leaves the link usable once the name is free.
    let up = link(
        &router,
        "stash.upload_link",
        serde_json::json!({"filename":"a.bin"}),
    )
    .await;
    let up = path(&up);
    assert_eq!(
        send(&router, "PUT", &up, b"new").await.status(),
        StatusCode::CONFLICT
    );
    let taken = service.list(&principal, None, None).await.unwrap();
    service
        .delete(&principal, &taken.files[0].file_id)
        .await
        .unwrap();
    assert_eq!(
        send(&router, "PUT", &up, b"new").await.status(),
        StatusCode::CREATED
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn text_that_came_through_a_link_can_be_read_as_text() {
    let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
    for (name, body, kind) in [
        ("notes.md", &b"# Caf\xc3\xa9"[..], "text/markdown"),
        ("bad.md", b"\xff\xfe", "application/octet-stream"),
        ("empty.txt", b"", "text/plain"),
    ] {
        let params = serde_json::json!({"filename": name});
        let up = path(&link(&router, "stash.upload_link", params).await);
        let sent = send(&router, "PUT", &up, body).await;
        assert_eq!(sent.status(), StatusCode::CREATED, "{name}");
        let found = service.list(&principal, None, None).await.unwrap();
        let file = found.files.iter().find(|file| file.display_name == name);
        let file = file.unwrap();
        assert_eq!(file.content_type, kind, "{name}");
        assert_eq!(file.size_bytes, body.len() as u64);
        if name == "notes.md" {
            let params = serde_json::json!({"uri": file.uri});
            let text = link(&router, "stash.read_text", params).await;
            assert!(text.to_string().contains("# Caf\u{e9}"), "{text}");
        }
    }
    runtime.shutdown().await;
}

#[tokio::test]
async fn a_download_that_sends_nothing_gives_the_link_back() {
    let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
    let file = service
        .save_text(&principal, "note.md", "kept", None, None)
        .await
        .unwrap();
    let down = link(
        &router,
        "stash.download_link",
        serde_json::json!({"file_id":file.file_id}),
    )
    .await;
    let down = path(&down);
    // The caller went away before the first byte was read.
    let unread = send(&router, "GET", &down, b"").await;
    assert_eq!(unread.status(), StatusCode::OK);
    drop(unread);
    // The link comes back from a task of its own, so give it a moment.
    let mut got = send(&router, "GET", &down, b"").await;
    for _ in 0..100 {
        if got.status() == StatusCode::OK {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        got = send(&router, "GET", &down, b"").await;
    }
    assert_eq!(got.status(), StatusCode::OK);
    assert_eq!(
        got.into_body().collect().await.unwrap().to_bytes(),
        &b"kept"[..]
    );
    // A download that sent the file used the link up for good.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        send(&router, "GET", &down, b"").await.status(),
        StatusCode::NOT_FOUND
    );
    runtime.shutdown().await;
}

#[tokio::test]
async fn an_action_body_has_room_for_a_whole_inline_file() {
    use base64::Engine as _;

    let (router, service, principal, runtime, _temp) = ready_router_fixture().await;
    // Base64 makes three bytes four, so this body is past 4 MiB.
    let data = base64::engine::general_purpose::STANDARD.encode(vec![7u8; 3 * 1024 * 1024]);
    let saved = ask(
        &router,
        "stash.save_file",
        serde_json::json!({"filename":"big.bin","data":data}),
    )
    .await;
    assert_eq!(saved.status(), StatusCode::OK);
    let stats = service.stats(&principal).await.unwrap();
    assert_eq!(stats.owned_file_count, 1);
    runtime.shutdown().await;
}
