//! The token form is offered exactly where the server would accept the token.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::IntoResponse as _;

use super::{auth_bearer_session, auth_session};
use crate::api::state::AppState;

/// An OAuth server that also accepts the operator's token.
async fn oauth_server(public_url: &str, directory: &tempfile::TempDir) -> AppState {
    let config = labby_auth::config::AuthConfig {
        mode: labby_auth::config::AuthMode::OAuth,
        public_url: Some(public_url.parse().unwrap()),
        sqlite_path: directory.path().join("auth.db"),
        key_path: directory.path().join("auth-key.pem"),
        admin_emails: vec!["owner@example.com".into()],
        google: labby_auth::config::GoogleConfig {
            client_id: "client".into(),
            client_secret: "secret".into(),
            callback_url: None,
            callback_path: "/auth/google/callback".into(),
            scopes: vec!["openid".into(), "email".into()],
        },
        token_encryption_key: Some(
            labby_auth::at_rest::TokenEncryptionKey::from_encoded(&"11".repeat(32)).unwrap(),
        ),
        ..Default::default()
    };
    let auth = labby_auth::state::AuthState::new(config.clone())
        .await
        .unwrap();
    AppState::new()
        .with_auth_config(config)
        .with_oauth_state(auth)
        .with_bearer_token(Some(Arc::from("operator-token")))
        .with_static_browser_session_state(
            labby_auth::static_session::StaticBrowserSessionState::new(false),
        )
}

#[tokio::test]
async fn an_oauth_server_offers_the_token_form_only_where_it_accepts_the_token() {
    for (public_url, host, accepted) in [
        ("http://localhost:8765", "192.168.1.20:8765", false),
        ("http://localhost:8765", "localhost:8765", true),
        ("https://lab.example.com", "lab.example.com", true),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let state = oauth_server(public_url, &directory).await;
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(host));

        let response = auth_session(State(state.clone()), headers.clone(), None, None)
            .await
            .into_response();
        let body = axum::body::to_bytes(response.into_body(), 16384)
            .await
            .unwrap();
        let session: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(session["authenticated"], false);
        assert_eq!(session["login_available"], true, "{host}: {session}");
        assert_eq!(
            session["bearer_login_available"], accepted,
            "{host}: {session}"
        );

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer operator-token"),
        );
        let exchange = auth_bearer_session(State(state), headers)
            .await
            .into_response();
        assert_eq!(
            exchange.status() != StatusCode::FORBIDDEN,
            accepted,
            "{host}"
        );
    }
}
