//! What a protected route answers itself when a request or its backend fails.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use serde_json::Value;
use tower::ServiceExt as _;
use wiremock::MockServer;

use crate::api::router::build_router;
use crate::api::router::tests::{
    issue_test_route_token, protected_named_upstream_config, test_lab_auth_state,
};
use crate::api::state::AppState;

/// A route at `/safe` in front of the upstream `restricted`, and a token for it.
async fn named_upstream_route(
    config: crate::config::LabConfig,
    tempdir: &tempfile::TempDir,
) -> (Router, String) {
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            tempdir.path().join("gateway.toml"),
            crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
        ),
    );
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    let auth_state = test_lab_auth_state().await;
    let token = issue_test_route_token(&auth_state, "https://mcp.example.com/safe");
    let app = build_router(
        AppState::new()
            .with_config(config)
            .with_gateway_manager(manager),
        Some("static-token".into()),
        Some(auth_state),
        None,
        &[],
    );
    (app, token)
}

async fn post(app: &Router, token: &str, body: &str) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/safe")
                .header(header::HOST, "mcp.example.com")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn json_body(response: Response) -> Value {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn a_body_that_is_not_json_is_a_bad_request() {
    let backend = MockServer::start().await;
    let tempdir = tempfile::tempdir().unwrap();
    let (app, token) =
        named_upstream_route(protected_named_upstream_config(&backend.uri()), &tempdir).await;
    let response = post(&app, &token, r#"{"jsonrpc":"2.0","#).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = json_body(response).await;
    assert_eq!(body["kind"], "bad_request");
    assert_eq!(body["origin"], "validation");
    assert_eq!(body["side_effects"], "none_expected");
    assert_eq!(body["recovery"]["action"], "revise_and_retry");
    assert!(backend.received_requests().await.unwrap().is_empty());
}
