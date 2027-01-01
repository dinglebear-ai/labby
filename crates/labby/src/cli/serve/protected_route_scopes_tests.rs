//! What the scopes of a token let it use on a protected route that serves a
//! part of this gateway, and on the main address.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt as _;

use super::*;

const PUBLIC_URL: &str = "https://lab.example.com";

/// The names in `tools/list` at the address `resource`, for an OAuth token of
/// that address with `scope`.
async fn tools(resource: &str, scope: &str) -> Vec<String> {
    let address = url::Url::parse(resource).unwrap();
    let dir = tempfile::tempdir().unwrap();
    // The route has the default scopes.
    let route = serde_json::from_value(serde_json::json!({
        "name": "team",
        "enabled": true,
        "public_host": "mcp.example.com",
        "public_path": "/team",
        "target": {"kind": "gateway_subset", "upstreams": ["files"], "expose_code_mode": true},
    }))
    .unwrap();
    let config = LabConfig {
        protected_mcp_routes: vec![route],
        ..LabConfig::default()
    };
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        ),
    );
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    let auth = labby_auth::state::AuthState::new(labby_auth::config::AuthConfig {
        mode: AuthMode::OAuth,
        public_url: Some(PUBLIC_URL.parse().unwrap()),
        sqlite_path: dir.path().join("auth.db"),
        key_path: dir.path().join("auth-key.pem"),
        google: labby_auth::config::GoogleConfig {
            client_id: "client".into(),
            client_secret: "secret".into(),
            ..Default::default()
        },
        token_encryption_key: Some(
            labby_auth::at_rest::TokenEncryptionKey::from_encoded(&"11".repeat(32)).unwrap(),
        ),
        ..Default::default()
    })
    .await
    .unwrap();
    let now = usize::try_from(labby_auth::util::now_unix()).unwrap();
    let token = auth
        .signing_keys
        .issue_access_token(&labby_auth::jwt::AccessClaims {
            iss: PUBLIC_URL.into(),
            sub: "person".into(),
            aud: resource.into(),
            exp: now + 3600,
            nbf: None,
            iat: now,
            jti: "token".into(),
            scope: scope.into(),
            azp: "client".into(),
            identity_issuer: None,
            identity_credential_id: None,
            grant_family: None,
            cnf: None,
        })
        .unwrap();
    let app = build_http_router(
        AppState::new()
            .with_config(config)
            .with_gateway_manager(manager),
        None,
        Some(auth),
        &crate::config::McpPreferences {
            allowed_hosts: Some(vec!["lab.example.com".into()]),
            ..Default::default()
        },
        &[],
        PeerNotifier::default(),
        true,
        false,
    )
    .unwrap();
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(address.path())
                .header("host", address.host_str().unwrap())
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2026-07-28")
                .header("mcp-method", "tools/list")
                .body(Body::from(
                    serde_json::json!({
                        "jsonrpc": "2.0", "id": 1, "method": "tools/list",
                        "params": {"_meta": {
                            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                            "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "1"},
                            "io.modelcontextprotocol/clientCapabilities": {},
                        }},
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    body["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("no tools in {body}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_protected_route_with_its_default_scopes_lets_a_token_run_tools() {
    let route = tools("https://mcp.example.com/team", "mcp:read mcp:write").await;
    assert!(route.iter().any(|name| name == "codemode"), "{route:?}");
    assert!(
        route.iter().any(|name| name == "codemode_read"),
        "{route:?}"
    );
}

/// These scopes belong to protected routes and give nothing here.
#[tokio::test]
async fn the_main_address_gives_the_scopes_of_a_protected_route_no_tools() {
    let main = tools("https://lab.example.com/mcp", "mcp:read mcp:write").await;
    assert!(
        !main.iter().any(|name| name.starts_with("codemode")),
        "{main:?}"
    );
}
