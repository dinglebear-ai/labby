use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use tower::ServiceExt as _;

use crate::api::{router::build_router_with_bearer, state::AppState};

async fn docs_page() -> (HeaderMap, String) {
    let response = build_router_with_bearer(AppState::new(), Some("secret-token".into()), None)
        .oneshot(
            Request::builder()
                .uri("/v1/docs")
                .header(header::AUTHORIZATION, "Bearer secret-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (parts, body) = response.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (parts.headers, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn the_docs_page_holds_no_script_and_loads_nothing() {
    let (headers, page) = docs_page().await;
    let lower = page.to_ascii_lowercase();
    for element in ["<script", "<link", "<img", "<iframe", "<object", "@import"] {
        assert!(!lower.contains(element), "{element}");
    }
    assert!(!lower.contains(" src="), "the page loads a resource");
    // Links stay on this page and its own spec.
    for target in page
        .split("href=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
    {
        assert!(
            target == "openapi.json" || target.starts_with("#schema-"),
            "{target}"
        );
    }
    let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(policy.starts_with("default-src 'none'"), "{policy}");
    assert!(policy.contains("frame-ancestors 'none'"), "{policy}");
    assert!(!policy.contains("script-src"), "{policy}");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
}

#[tokio::test]
async fn the_docs_page_lists_every_operation_and_schema_of_the_spec() {
    let (_, page) = docs_page().await;
    let state = AppState::new();
    let spec = crate::api::openapi::build_openapi_spec(state.registry.services()).unwrap();
    let spec: serde_json::Value = serde_json::from_str(&spec).unwrap();
    let paths = spec["paths"].as_object().unwrap();
    assert!(paths.contains_key("/v1/gateway"));
    for (path, item) in paths {
        for method in item.as_object().unwrap().keys() {
            let heading = format!(
                "<code class=\"method\">{}</code> <code>{path}</code>",
                method.to_ascii_uppercase()
            );
            assert!(page.contains(&heading), "{method} {path}");
        }
    }
    for name in spec["components"]["schemas"].as_object().unwrap().keys() {
        assert!(page.contains(&format!("id=\"schema-{name}\"")), "{name}");
    }
}

#[test]
fn spec_text_is_shown_as_text() {
    let markup = r#"</code><script src="https://example.com/x.js">'&"#;
    let spec = serde_json::json!({
        "info": {"description": markup},
        "paths": {markup: {"get": {
            "summary": markup,
            "parameters": [{"name": markup}],
            "responses": {"200": {"description": markup, "content": {
                markup: {"schema": {"$ref": format!("#/components/schemas/{markup}")}}
            }}},
        }}},
        "components": {"schemas": {markup: {"description": markup}}},
    });
    let page = super::render(&spec.to_string());
    assert!(!page.contains("<script"), "{page}");
    assert!(page.contains("&#60;script src="), "{page}");
}
