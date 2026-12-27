#[cfg(feature = "gateway")]
use super::*;

#[cfg(feature = "gateway")]
async fn protected_route_app(
    name: &str,
    backend_uri: &str,
    tempdir: &tempfile::TempDir,
) -> (Router, String) {
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            tempdir.path().join("gateway.toml"),
            crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
        ),
    );
    let config = protected_route_config(name, "mcp.example.com", &format!("/{name}"), backend_uri);
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    let auth_state = test_lab_auth_state().await;
    let token = issue_test_route_token(&auth_state, &format!("https://mcp.example.com/{name}"));
    let app = build_router(
        AppState::new()
            .with_config(config)
            .with_gateway_manager(manager),
        Some("static-token".to_string()),
        Some(auth_state),
        None,
        &[],
    );
    (app, token)
}

/// Any `Mcp-*` routing header the client sent reaches the backend, which
/// checks it against the request body.
#[cfg(feature = "gateway")]
#[tokio::test]
async fn protected_mcp_route_forwards_mcp_routing_headers() {
    let backend = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&backend)
        .await;
    let tempdir = tempfile::tempdir().unwrap();
    let (app, token) = protected_route_app("headers", &backend.uri(), &tempdir).await;
    let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/headers")
                    .header(header::HOST, "mcp.example.com")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("mcp-protocol-version", "2026-07-28")
                    .header("mcp-method", "tools/list")
                    .header("mcp-name", "codemode")
                    .header("mcp-param-region", "us-west1")
                    .header("mcp-param-tenant", "=?base64?w6k=?=")
                    .header("x-other", "not-forwarded")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":"codemode"}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let requests = backend.received_requests().await.unwrap();
    let headers = &requests[0].headers;
    for (name, expected) in [
        // Always the method of the forwarded body.
        ("mcp-method", "tools/call"),
        ("mcp-name", "codemode"),
        ("mcp-param-region", "us-west1"),
        ("mcp-param-tenant", "=?base64?w6k=?="),
        ("mcp-protocol-version", "2026-07-28"),
    ] {
        let values = headers.get_all(name).iter().collect::<Vec<_>>();
        assert_eq!(values, [expected], "{name}");
    }
    assert!(!headers.contains_key("x-other"));
    assert_ne!(
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok()),
        Some(format!("Bearer {token}").as_str())
    );
}

/// The backend redirect policy is the one of every other upstream: 307 and
/// 308 on the same origin, nothing else.
#[cfg(feature = "gateway")]
#[tokio::test]
async fn protected_mcp_route_follows_only_same_origin_redirects() {
    let other = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_string("other-origin"))
        .mount(&other)
        .await;
    let backend = MockServer::start().await;
    for (from, status, target) in [
        ("/mcp/other-302", 302, format!("{}/private", other.uri())),
        ("/mcp/other-307", 307, format!("{}/private", other.uri())),
        ("/mcp/same-303", 303, "/mcp/final".to_owned()),
        ("/mcp/same-307", 307, "/mcp/final".to_owned()),
    ] {
        Mock::given(path(from))
            .respond_with(ResponseTemplate::new(status).insert_header("location", &*target))
            .mount(&backend)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/mcp/final"))
        .respond_with(ResponseTemplate::new(200).set_body_string("same-origin"))
        .mount(&backend)
        .await;

    let tempdir = tempfile::tempdir().unwrap();
    let (app, token) = protected_route_app("redirects", &backend.uri(), &tempdir).await;
    for (suffix, status, expected) in [
        ("other-302", 302, ""),
        ("other-307", 307, ""),
        ("same-303", 303, ""),
        ("same-307", 200, "same-origin"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/redirects/{suffix}"))
                    .header(header::HOST, "mcp.example.com")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","method":"ping","id":1,"params":{}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{suffix}");
        assert!(!response.headers().contains_key(header::LOCATION));
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(body, expected, "{suffix}");
    }
    assert!(other.received_requests().await.unwrap().is_empty());
}
