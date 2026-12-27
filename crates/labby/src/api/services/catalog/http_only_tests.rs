//! The HTTP API lists the actions that only it runs, and nothing else does.
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::Value;
use tower::ServiceExt;

use crate::api::state::AppState;

const HTTP_ONLY: [&str; 6] = [
    "clients.session.start",
    "clients.session.revoke",
    "readiness.state",
    "readiness.clients.defer",
    "mcp.verification.tools",
    "mcp.verification.call",
];

async fn get(path: &str) -> Value {
    let state = AppState::from_registry(crate::registry::build_default_registry());
    let response = crate::api::router::build_router_with_bearer(state, Some("token".into()), None)
        .oneshot(
            Request::get(path)
                .header(header::AUTHORIZATION, "Bearer token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

/// The names marked `http_only`, in catalog order.
fn marked(actions: &Value) -> Vec<&str> {
    let actions = actions.as_array().unwrap();
    assert!(
        actions
            .iter()
            .any(|action| action["name"] == "settings.schema")
    );
    actions
        .iter()
        .filter(|action| action["http_only"] == true)
        .map(|action| action["name"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn both_http_listings_carry_the_http_only_setup_actions() {
    let mut expected = HTTP_ONLY.to_vec();
    expected.sort_unstable();
    let mut listed = get("/v1/setup/actions").await;
    let mut names = marked(&listed);
    names.sort_unstable();
    assert_eq!(names, expected);

    listed = get("/v1/catalog").await;
    let setup = listed["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|service| service["name"] == "setup")
        .unwrap();
    let mut names = marked(&setup["actions"]);
    names.sort_unstable();
    assert_eq!(names, expected);
}
