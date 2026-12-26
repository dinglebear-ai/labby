use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use serde_json::Value;
use tower::ServiceExt as _;

use crate::api::router::{build_router_with_bearer, service_dispatch_path};
use crate::api::state::AppState;

const JSON: Option<&str> = Some("application/json");

fn app(tempdir: &tempfile::TempDir) -> Router {
    let state = AppState::new();
    #[cfg(feature = "gateway")]
    let state = state.with_gateway_manager(Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            tempdir.path().join("gateway.toml"),
            crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
        ),
    ));
    #[cfg(not(feature = "gateway"))]
    let _ = (tempdir, Arc::new(()));
    build_router_with_bearer(state, Some("secret-token".into()), None)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9001))))
}

async fn send(
    app: &Router,
    method: Method,
    path: &str,
    content_type: Option<&str>,
    body: String,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "localhost")
        .header(header::AUTHORIZATION, "Bearer secret-token");
    if let Some(content_type) = content_type {
        request = request.header(header::CONTENT_TYPE, content_type);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&body);
    let json = serde_json::from_slice(&body)
        .unwrap_or_else(|_| panic!("{path} answered {status} without an envelope: {text}"));
    (status, json)
}

fn assert_refused(path: &str, (status, body): &(StatusCode, Value), kind: &str) {
    assert_eq!(body["kind"], kind, "{path}: {body}");
    assert_eq!(body["origin"], "validation", "{path}: {body}");
    assert_eq!(body["side_effects"], "none_expected", "{path}: {body}");
    assert!(body["recovery"]["guidance"].is_string(), "{path}: {body}");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "{path}: {body}"
    );
    let expected = if kind == "content_too_large" {
        StatusCode::PAYLOAD_TOO_LARGE
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    assert_eq!(*status, expected, "{path}: {body}");
}

#[tokio::test]
async fn unreadable_action_requests_get_the_error_envelope_on_every_service() {
    let tempdir = tempfile::tempdir().unwrap();
    let app = app(&tempdir);
    let state = AppState::new();
    let mut checked = 0;
    for service in state.registry.services() {
        // Stash has no dispatch route of this shape, and `lab_admin` is MCP only.
        if matches!(service.name, "lab_admin" | "stash") {
            continue;
        }
        let path = service_dispatch_path(service.name);
        for (content_type, body) in [
            (JSON, r#"{"action":"#),
            (JSON, r#"{"params":{}}"#),
            (JSON, r#"{"action":7}"#),
            (JSON, ""),
            (None, r#"{"action":"help"}"#),
        ] {
            let answer = send(&app, Method::POST, &path, content_type, body.into()).await;
            assert_refused(&path, &answer, "validation_failed");
        }
        checked += 1;
    }
    assert!(checked >= 4, "only {checked} services were checked");
}

#[tokio::test]
async fn a_missing_field_is_named() {
    let tempdir = tempfile::tempdir().unwrap();
    let (_, body) = send(
        &app(&tempdir),
        Method::POST,
        "/v1/setup",
        JSON,
        r#"{"params":{}}"#.into(),
    )
    .await;
    let message = body["message"].as_str().unwrap();
    assert!(message.contains("missing field `action`"), "{message}");
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn other_v1_bodies_and_queries_get_the_error_envelope() {
    let tempdir = tempfile::tempdir().unwrap();
    let app = app(&tempdir);
    for path in [
        "/v1/palette/execute",
        "/v1/notifications/agent",
        "/v1/oauth/relay/machines",
        "/v1/auth/allowed-emails",
        "/v1/gateway/oauth/probe",
        "/v1/gateway/oauth/start",
    ] {
        let answer = send(&app, Method::POST, path, JSON, "{".into()).await;
        assert_refused(path, &answer, "validation_failed");
    }
    for path in [
        "/v1/palette/search?limit=many",
        "/v1/palette/schema",
        "/v1/gateway/oauth/status",
    ] {
        let answer = send(&app, Method::GET, path, None, String::new()).await;
        assert_refused(path, &answer, "validation_failed");
    }
    let path = "/v1/notifications/agent";
    let body = format!("\"{}\"", "x".repeat(9000));
    let answer = send(&app, Method::POST, path, JSON, body).await;
    assert_refused(path, &answer, "content_too_large");
}
