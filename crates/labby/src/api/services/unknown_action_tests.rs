//! What the action endpoints answer to `help`, `schema` and a mistyped action.
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::{Extension, Router};
use labby_auth::{AuthContext, Authenticator, VerifiedIdentity};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::api::state::AppState;

async fn post(router: Router<AppState>, scope: &str, body: Value) -> (StatusCode, Value) {
    let auth = AuthContext {
        sub: "person".to_owned(),
        actor_key: None,
        scopes: vec![scope.to_owned()],
        issuer: "test".to_owned(),
        via_session: false,
        csrf_token: None,
        email: None,
    };
    let identity =
        VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:primary")
            .unwrap();
    let response = router
        .layer(Extension(auth))
        .layer(Extension(identity))
        .with_state(state())
        .oneshot(
            Request::post("/")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn state() -> AppState {
    AppState::from_registry(crate::registry::build_default_registry())
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn a_mistyped_gateway_action_is_unknown_to_everybody() {
    for scope in ["lab:admin", "lab", "lab:read"] {
        for action in ["lst", "gateway.lst", "gateway.loadout.lst"] {
            let (status, body) = post(
                super::gateway::routes(state()).router,
                scope,
                json!({ "action": action, "params": {} }),
            )
            .await;
            assert_eq!(body["kind"], "unknown_action", "{scope} {action}: {body}");
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            let valid = body["valid"].as_array().unwrap();
            assert!(valid.contains(&json!("gateway.list")), "{body}");
        }
        let (_, body) = post(
            super::gateway::routes(state()).router,
            scope,
            json!({ "action": "gateway.add", "params": {} }),
        )
        .await;
        assert_ne!(body["kind"], "unknown_action", "{scope}: {body}");
    }
}

#[cfg(feature = "skills")]
#[tokio::test]
async fn artifacts_answers_the_help_and_schema_it_offers() {
    let artifacts = || super::skills::routes(state()).router;
    let (status, help) = post(
        artifacts(),
        "lab:read",
        json!({ "action": "help", "params": {} }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{help}");
    let action = help["actions"][0]["name"].clone();
    assert!(action.is_string(), "{help}");

    let (status, schema) = post(
        artifacts(),
        "lab:read",
        json!({ "action": "schema", "params": { "action": action } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{schema}");
    assert_eq!(schema["action"], action, "{schema}");
}
