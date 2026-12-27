use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use serde_json::Value;
use tower::ServiceExt as _;

use super::routes;
use crate::api::oauth::AuthContext;
use crate::api::state::AppState;
use crate::notifications::NotificationCenter;

async fn list(center: NotificationCenter, scope: &str) -> (StatusCode, Value) {
    let state = AppState::new().with_notification_center(Arc::new(center));
    let auth = AuthContext {
        sub: "operator".into(),
        actor_key: None,
        scopes: vec![scope.into()],
        issuer: "test".into(),
        via_session: false,
        csrf_token: None,
        email: None,
    };
    let response = Router::new()
        .merge(routes(state.clone()).router)
        .layer(Extension(auth))
        .with_state(state)
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 16384)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn notifications_that_could_not_be_read_are_not_an_empty_list() {
    let (status, body) = list(NotificationCenter::default(), "lab:admin").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, serde_json::json!({"notifications": []}));

    let (status, body) = list(NotificationCenter::unreadable(), "lab:admin").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["kind"], "service_unavailable");
    assert!(body.get("notifications").is_none(), "{body}");
    let message = body["message"].as_str().unwrap();
    assert!(message.contains("notifications.json"), "{message}");

    // Only administrators learn about the state of the file.
    let (status, body) = list(NotificationCenter::unreadable(), "lab").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["kind"], "forbidden");
}
