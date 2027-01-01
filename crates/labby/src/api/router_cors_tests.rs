use axum::body::Body;
use axum::http::{Request, header};
use tower::ServiceExt as _;

use super::*;

/// `*` is not a listed origin. It neither stops the start nor opens the API to
/// every site, and the origins beside it still count.
#[tokio::test]
async fn a_wildcard_cors_origin_is_ignored() {
    let configured = ["*".to_owned(), "https://admin.example.com".to_owned()];
    let app = Router::new()
        .route("/", get(|| async {}))
        .layer(build_cors_layer(&configured));
    for (origin, allowed) in [
        ("https://admin.example.com", true),
        ("https://elsewhere.example.com", false),
    ] {
        let request = Request::get("/")
            .header(header::ORIGIN, origin)
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let answer = response.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN);
        assert_eq!(answer.is_some(), allowed, "{origin}: {answer:?}");
    }
}
