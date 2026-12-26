//! How long the parameters of a sign-in that nobody has completed may be.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use tower::ServiceExt as _;

use crate::authorize::tests::test_auth_state_with_registered_client;
use crate::state::AuthState;

const CHALLENGE: &str = "code_challenge";

fn app(state: &AuthState) -> Router {
    crate::routes::router(state.clone())
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 9001))))
}

async fn get(state: &AuthState, path: &str, query: &[(&str, &str)]) -> Response {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(query)
        .finish();
    app(state)
        .oneshot(
            Request::builder()
                .uri(format!("{path}?{query}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

/// `/authorize` for the registered client with one parameter replaced.
async fn authorize(state: &AuthState, name: &str, value: &str) -> Response {
    let mut query = vec![
        ("response_type", "code"),
        ("client_id", "client"),
        ("redirect_uri", "http://127.0.0.1:7777/callback"),
        ("state", "abc"),
        ("scope", "lab"),
        (CHALLENGE, "pkce"),
        ("code_challenge_method", "S256"),
    ];
    query.retain(|(existing, _)| *existing != name);
    query.push((name, value));
    get(state, "/authorize", &query).await
}

#[tokio::test]
async fn authorize_refuses_an_oversized_parameter_and_stores_nothing() {
    let state = test_auth_state_with_registered_client().await;
    let scopes = "lab ".repeat(1025);
    let long = "a".repeat(4097);
    for (name, value) in [
        ("client_id", &long[..2049]),
        ("redirect_uri", &long[..2049]),
        ("resource", &long[..2049]),
        ("state", &long),
        ("scope", &scopes),
        (CHALLENGE, &long[..129]),
    ] {
        let response = authorize(&state, name, value).await;
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{name}"
        );
        assert!(!response.headers().contains_key(header::LOCATION), "{name}");
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["kind"], "validation_failed", "{name}");
        let message = body["message"].as_str().unwrap();
        assert!(
            message.starts_with(&format!("{name} must not")),
            "{message}"
        );
    }
    assert_eq!(state.store.count_pending_oauth_states().await.unwrap(), 0);
}

#[tokio::test]
async fn authorize_accepts_the_longest_state_scope_and_challenge() {
    let state = test_auth_state_with_registered_client().await;
    let long = "a".repeat(4096);
    let scopes = "lab ".repeat(1024);
    for (name, value) in [
        ("state", long.as_str()),
        ("scope", &scopes),
        (CHALLENGE, &long[..128]),
    ] {
        let response = authorize(&state, name, value).await;
        assert_eq!(response.status(), StatusCode::FOUND, "{name}");
        let location = response.headers()[header::LOCATION].to_str().unwrap();
        assert!(location.contains("accounts.google.com"), "{location}");
    }
    assert_eq!(state.store.count_pending_oauth_states().await.unwrap(), 3);
}

#[tokio::test]
async fn browser_login_does_not_store_an_oversized_return_address() {
    let state = test_auth_state_with_registered_client().await;
    let longest = format!("/{}", "a".repeat(4095));
    let longer = format!("{longest}a");
    for (requested, stored) in [(longest.as_str(), longest.as_str()), (&longer, "/")] {
        let response = get(&state, "/auth/login", &[("return_to", requested)]).await;
        let location = response.headers()[header::LOCATION].to_str().unwrap();
        let location = url::Url::parse(location).unwrap();
        let (_, login_state) = location
            .query_pairs()
            .find(|(name, _)| name == "state")
            .unwrap();
        let login = state
            .store
            .take_bound_browser_login_state(&login_state)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(login.value.return_to, stored);
    }
}
