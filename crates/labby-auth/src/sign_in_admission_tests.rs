//! What callers who have not signed in may leave in the auth database.

use std::net::{IpAddr, SocketAddr};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use tower::ServiceExt as _;

use crate::authorize::tests::{
    test_auth_config, test_auth_state_with_config, test_auth_state_with_mock_google,
};
use crate::routes::router;
use crate::state::AuthState;
use crate::types::RegisteredClient;
use crate::util::now_unix;

const CALLBACK: &str = "http://127.0.0.1:7777/callback";

fn client(client_id: &str, created_at: i64) -> RegisteredClient {
    RegisteredClient {
        client_id: client_id.into(),
        redirect_uris: vec![CALLBACK.into()],
        created_at,
        token_endpoint_auth_method: "none".into(),
        token_endpoint_auth_methods: Vec::new(),
        jwks: None,
        jwks_uri: None,
    }
}

async fn send(state: &AuthState, from: &str, request: axum::http::request::Builder) -> StatusCode {
    send_body(state, from, request, String::new()).await.0
}

async fn send_body(
    state: &AuthState,
    from: &str,
    request: axum::http::request::Builder,
    body: String,
) -> (StatusCode, serde_json::Value) {
    let from: IpAddr = from.parse().unwrap();
    let response = router(state.clone())
        .oneshot(
            request
                .extension(ConnectInfo(SocketAddr::from((from, 1234))))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
    )
}

fn authorize(client_state: &str) -> axum::http::request::Builder {
    Request::builder().uri(format!(
        "/authorize?response_type=code&client_id=client&redirect_uri=http%3A%2F%2F127.0.0.1%3A7777%2Fcallback&state={client_state}&scope=lab&code_challenge=challenge&code_challenge_method=S256"
    ))
}

async fn register(state: &AuthState, redirect_uris: &[String]) -> (StatusCode, serde_json::Value) {
    send_body(
        state,
        "192.0.2.1",
        Request::builder()
            .method("POST")
            .uri("/register")
            .header(header::CONTENT_TYPE, "application/json"),
        serde_json::json!({ "redirect_uris": redirect_uris }).to_string(),
    )
    .await
}

fn count(state: &AuthState, query: &str) -> i64 {
    rusqlite::Connection::open(&state.config.sqlite_path)
        .unwrap()
        .query_row(query, [], |row| row.get(0))
        .unwrap()
}

async fn with_client() -> AuthState {
    let state = test_auth_state_with_config(test_auth_config()).await;
    state
        .store
        .register_client(client("client", now_unix()))
        .await
        .unwrap();
    state
}

#[tokio::test]
async fn registrations_nobody_signed_in_with_are_bounded() {
    let state = test_auth_state_with_mock_google().await;
    // The oldest of all, but somebody signs in with it.
    state
        .store
        .register_client(client("client", 0))
        .await
        .unwrap();
    let signed_in = send(
        &state,
        "192.0.2.1",
        Request::builder().uri("/auth/google/callback?state=good-state&code=upstream-code"),
    )
    .await;
    assert_eq!(signed_in, StatusCode::SEE_OTHER);
    state
        .store
        .execute_test_statement(
            "INSERT INTO registered_clients (client_id, redirect_uris, created_at)
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 6000)
             SELECT 'dcr_' || i, '[\"http://127.0.0.1:7777/callback\"]', i FROM n",
        )
        .await
        .unwrap();
    // Somebody is at the login page with the second oldest right now.
    let mut waiting = authorize("waiting").uri_ref().unwrap().to_string();
    waiting = waiting.replace("client_id=client", "client_id=dcr_1");
    let status = send(&state, "192.0.2.1", Request::builder().uri(waiting)).await;
    assert_eq!(status, StatusCode::OK);

    let (status, registered) = register(&state, &[CALLBACK.to_string()]).await;

    assert_eq!(status, StatusCode::CREATED);
    let kept = count(&state, "SELECT COUNT(*) FROM registered_clients");
    assert!(kept < 4200, "{kept} registrations kept");
    for (client_id, kept) in [
        ("client", true),
        ("dcr_1", true),
        ("dcr_2", false),
        ("dcr_6000", true),
        (registered["client_id"].as_str().unwrap(), true),
    ] {
        let found = state.store.find_client(client_id).await.unwrap().is_some();
        assert_eq!(found, kept, "{client_id}");
    }
}

/// A client that was signed in with before Labby kept note of it counts as
/// used; a sign-in that was pending during the upgrade still finishes.
#[tokio::test]
async fn an_upgrade_keeps_clients_in_use_and_pending_sign_ins() {
    let state = test_auth_state_with_mock_google().await;
    let now = now_unix();
    for client_id in ["held", "idle"] {
        state
            .store
            .register_client(client(client_id, 1))
            .await
            .unwrap();
    }
    state
        .store
        .upsert_refresh_token(crate::types::RefreshTokenRow {
            refresh_token: "held-refresh".into(),
            client_id: "held".into(),
            subject: "subject".into(),
            resource: "https://lab.example.com/mcp".into(),
            scope: "lab".into(),
            provider_refresh_token: None,
            created_at: now,
            expires_at: now + 3600,
        })
        .await
        .unwrap();
    state
        .store
        .execute_test_statement(
            "DROP INDEX idx_registered_clients_unused;
             ALTER TABLE registered_clients DROP COLUMN used_at;
             PRAGMA user_version = 20;",
        )
        .await
        .unwrap();
    let upgraded = AuthState::for_tests(
        (*state.config).clone(),
        state.store.reopen_for_test().await.unwrap(),
        (*state.signing_keys).clone(),
        state.google().clone(),
    );
    for (client_id, used) in [("held", 1), ("idle", 0)] {
        let query = format!(
            "SELECT used_at IS NOT NULL FROM registered_clients WHERE client_id = '{client_id}'"
        );
        assert_eq!(count(&upgraded, &query), used, "{client_id}");
    }
    let signed_in = send(
        &upgraded,
        "192.0.2.1",
        Request::builder().uri("/auth/google/callback?state=good-state&code=upstream-code"),
    )
    .await;
    assert_eq!(signed_in, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn a_registration_holds_a_bounded_amount_of_data() {
    let state = with_client().await;
    let long = |n: usize| format!("http://127.0.0.1:7777/{}", "a".repeat(n));
    let (status, _) = register(&state, &[long(2000), long(2000)]).await;
    assert_eq!(status, StatusCode::CREATED);
    for uris in [vec![long(10_000)], vec![long(200); 100]] {
        let (status, body) = register(&state, &uris).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "invalid_client_metadata");
    }
}
