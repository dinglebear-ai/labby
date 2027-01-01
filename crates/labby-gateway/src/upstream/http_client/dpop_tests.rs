//! Requests with a token that the upstream tied to Labby's key (DPoP).

use std::collections::HashMap;
use std::sync::Arc;

use labby_auth::dpop::{ProofTarget, verify_proof};
use labby_auth::upstream::store::SqliteCredentialStore;
use rmcp::model::ClientJsonRpcMessage;
use rmcp::transport::auth::CredentialStore as _;
use rmcp::transport::streamable_http_client::StreamableHttpClient as _;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

use super::BodyCappedHttpClient;

/// Store a credential as a sign-in would, so its token is known as bound.
async fn bound(directory: &tempfile::TempDir, token: &str) {
    let store = SqliteCredentialStore::new(
        labby_auth::sqlite::SqliteStore::open(directory.path().join("auth.db"))
            .await
            .unwrap(),
        labby_auth::upstream::encryption::load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
            .unwrap(),
        "bound",
        "alice",
    );
    let credentials = serde_json::from_value(serde_json::json!({
        "client_id": "client",
        "token_response": {"access_token": token, "token_type": "DPoP", "expires_in": 3600},
        "granted_scopes": [],
        "token_received_at": 1,
    }))
    .unwrap();
    store.save(credentials).await.unwrap();
}

#[tokio::test]
async fn every_request_proves_its_own_method_and_a_bearer_stays_one() {
    drop(rustls::crypto::ring::default_provider().install_default());
    let directory = tempfile::tempdir().unwrap();
    bound(&directory, "gateway-bound-token").await;
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(202))
        .mount(&server)
        .await;
    let client = BodyCappedHttpClient::new(reqwest::Client::new(), 1024);
    let uri: Arc<str> = format!("{}/mcp", server.uri()).into();
    let message: ClientJsonRpcMessage = serde_json::from_value(serde_json::json!({
        "jsonrpc": "2.0", "method": "notifications/initialized",
    }))
    .unwrap();
    for token in ["gateway-bound-token", "plain-token"] {
        client
            .post_message(
                Arc::clone(&uri),
                message.clone(),
                None,
                Some(token.into()),
                HashMap::new(),
            )
            .await
            .unwrap();
        // The stub sends no stream; only the request matters.
        assert!(
            client
                .get_stream(
                    Arc::clone(&uri),
                    None,
                    None,
                    Some(token.into()),
                    HashMap::new()
                )
                .await
                .is_err()
        );
        client
            .delete_session(
                Arc::clone(&uri),
                "session".into(),
                Some(token.into()),
                HashMap::new(),
            )
            .await
            .unwrap();
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 6);
    for request in &requests[..3] {
        assert_eq!(request.headers["authorization"], "DPoP gateway-bound-token");
        verify_proof(
            request.headers["dpop"].to_str().unwrap(),
            ProofTarget {
                method: request.method.as_str(),
                uris: &[uri.to_string()],
                access_token: Some("gateway-bound-token"),
            },
        )
        .unwrap();
    }
    for request in &requests[3..] {
        assert_eq!(request.headers["authorization"], "Bearer plain-token");
        assert!(!request.headers.contains_key("dpop"));
    }
}
