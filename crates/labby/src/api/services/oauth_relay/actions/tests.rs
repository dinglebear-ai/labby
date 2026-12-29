use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::json;
use tower::ServiceExt as _;

use super::*;
use crate::oauth::public_relay::{MachineId, PublicRelayRegistryManager, PublicRelayRegistryStore};

fn auth(scope: &str) -> Extension<AuthContext> {
    Extension(AuthContext {
        sub: "somebody".into(),
        actor_key: None,
        scopes: vec![scope.into()],
        issuer: "test".into(),
        via_session: false,
        csrf_token: None,
        email: None,
    })
}

async fn state(dir: &tempfile::TempDir) -> AppState {
    let store = PublicRelayRegistryStore::new(dir.path().join("registry.json"));
    let manager = PublicRelayRegistryManager::load(store).await.unwrap();
    AppState::new().with_public_relay_manager(Arc::new(manager))
}

async fn post_action(
    state: &AppState,
    scope: &str,
    action: &str,
    params: Value,
) -> (StatusCode, Value) {
    let response = routes(state.clone())
        .router
        .layer(auth(scope))
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"action": action, "params": params}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn every_relay_action_requires_admin() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(&dir).await;
    let actions = ACTIONS
        .iter()
        .filter(|action| !matches!(action.name, "help" | "schema"));
    for action in actions {
        assert!(action.requires_admin, "{}", action.name);
        let (status, body) = post_action(&state, "lab", action.name, json!({})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{}: {body}", action.name);
    }
    let (status, _) = post_action(&state, "lab", "help", json!({})).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn the_first_machine_an_admin_adds_is_served_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let _home = crate::dispatch::helpers::TestLabHomeGuard::set(dir.path().to_path_buf());
    let state = state(&dir).await;

    let params = json!({"machine_id": "devhost", "target": "100.99.0.1"});
    let (status, body) = post_action(&state, "lab:admin", "oauth_relay.add", params.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["restart_required"], false);
    let manager = state.public_relay.as_ref().unwrap();
    assert!(
        manager
            .resolve(&MachineId::parse("devhost").unwrap())
            .await
            .is_ok()
    );

    let (status, body) = post_action(&state, "lab:admin", "oauth_relay.add", params).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}
