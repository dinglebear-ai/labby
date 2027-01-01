//! Searching inside files that arrived through the upload route.

use super::*;
use http_body_util::BodyExt as _;

async fn answer(router: &Router, request: Request<Body>) -> (StatusCode, serde_json::Value) {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

async fn upload(router: &Router, name: &str, body: &'static [u8]) -> String {
    let (status, saved) = answer(
        router,
        Request::builder()
            .method("POST")
            .uri("/v1/stash/uploads")
            .header("x-labby-stash-filename", name)
            .header(header::CONTENT_LENGTH, body.len().to_string())
            .body(Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    saved["file_id"].as_str().unwrap().to_owned()
}

async fn list(router: &Router, query: &str) -> (StatusCode, serde_json::Value) {
    answer(
        router,
        Request::builder()
            .uri(format!("/v1/stash?{query}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

#[tokio::test]
async fn an_uploaded_markdown_file_is_found_by_a_word_inside_it() {
    let (router, _service, _principal, runtime, _temp) = ready_router_fixture().await;
    let notes = upload(&router, "notes.md", b"The quiet heron nests by the river").await;
    let binary = upload(&router, "heron.bin", b"heron\0\xff").await;

    let (status, page) = list(&router, "query=heron&in=content").await;
    assert_eq!(status, StatusCode::OK);
    let files = page["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["file_id"], notes.as_str());
    assert_eq!(files[0]["snippet"], "The quiet heron nests by the river");

    // Without `in`, and with `in=name`, the query looks at names as before.
    for query in ["query=heron", "query=heron&in=name"] {
        let (status, page) = list(&router, query).await;
        assert_eq!(status, StatusCode::OK);
        let files = page["files"].as_array().unwrap();
        assert_eq!(files.len(), 1, "{query}");
        assert_eq!(files[0]["file_id"], binary.as_str());
        assert!(files[0].get("snippet").is_none());
    }
    let (status, page) = list(&router, "query=river&in=content&folder=elsewhere").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["files"].as_array().unwrap().len(), 0);

    for refused in [
        "in=content",
        "query=heron&in=everything",
        "query=heron&inside=content",
    ] {
        let (status, _) = list(&router, refused).await;
        assert!(status.is_client_error(), "{refused}: {status}");
    }
    runtime.shutdown().await;
}
