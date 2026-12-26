use axum::http::{StatusCode, header};

use super::response_blocking;

#[tokio::test]
async fn mockup_pages_carry_the_console_page_headers() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("layout.html"), "<p>Layout</p>").unwrap();
    for (name, text) in [
        ("layout", "<p>Layout</p>"),
        ("absent", "No 'absent' mockup"),
    ] {
        let response = response_blocking(directory.path(), Some(name));
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        let (parts, body) = response.into_parts();
        for (header, expected) in [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "private, no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                crate::api::web::PAGE_CONTENT_SECURITY_POLICY,
            ),
        ] {
            assert_eq!(
                parts
                    .headers
                    .get(&header)
                    .map(|value| value.to_str().unwrap()),
                Some(expected),
                "{name}: {header}"
            );
        }
        let body = axum::body::to_bytes(body, 4096).await.unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains(text), "{body}");
    }
}
