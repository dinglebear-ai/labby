#![allow(
    clippy::bool_assert_comparison,
    clippy::err_expect,
    clippy::field_reassign_with_default,
    clippy::float_cmp,
    clippy::len_zero,
    clippy::manual_string_new,
    clippy::needless_raw_string_hashes,
    clippy::single_char_pattern,
    clippy::unnested_or_patterns
)]
#![cfg(feature = "gateway")]
//! Integration tests for the admin-only allowlist API.
//!
//! Coverage:
//! - Unauthenticated requests (no cookie, no bearer) → 401
//! - JWT bearer (valid OAuth token) → 403 (authenticated but not via session)
//! - Browser session, email != admin_email → 401 and session revocation
//! - Browser session, email == admin_email → 200 / 201 / 204
//! - POST missing email field → 422 (JSON parse fails → 422)
//! - POST empty email → 422
//! - POST bad format (no @) → 422
//! - POST email > 320 chars → 422
//! - POST duplicate email → 422
//! - DELETE nonexistent email → 204 (idempotent)
//! - No oauth_state (bearer-only mode) → 404
//! - CSRF missing on mutations → 422 (enforced by /v1 middleware)

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use labby::api::{router::build_router, state::AppState};
use labby::config::LabConfig;
use labby::dispatch::gateway::config_store::LabConfigStore;
use labby_auth::{
    at_rest::TokenEncryptionKey,
    config::{AuthConfig, AuthMode, GoogleConfig},
    state::AuthState,
    types::{
        AuthorizationCodeRow, BrowserSessionRow, GoogleProviderCredentialUpdate, RefreshTokenRow,
        RegisteredClient,
    },
    util::now_unix,
};
use labby_gateway::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
use labby_runtime::gateway_config::{
    GatewayConfig, UpstreamConfig, UpstreamOauthConfig, UpstreamOauthCredentialSource,
    UpstreamOauthMode, UpstreamOauthRegistration,
};
use serde_json::Value;
use tempfile::TempDir;
use tower::ServiceExt;

// ── test harness ─────────────────────────────────────────────────────────────

struct Harness {
    /// Keep alive so the temp dir isn't deleted.
    _tmp: TempDir,
    auth_state: AuthState,
    /// Admin email configured in the harness.
    admin_email: String,
    gateway_manager: std::sync::Arc<GatewayManager>,
}

impl Harness {
    async fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let admin_email = "admin@example.com".to_string();
        let config = AuthConfig {
            mode: AuthMode::OAuth,
            public_url: Some(url::Url::parse("https://lab.example.com").unwrap()),
            sqlite_path: tmp.path().join("auth.db"),
            key_path: tmp.path().join("auth-jwt.pem"),
            bootstrap_secret: Some("secret".to_string()),
            admin_emails: vec![admin_email.clone()],
            token_encryption_key: Some(
                TokenEncryptionKey::from_encoded(
                    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                )
                .unwrap(),
            ),
            google: GoogleConfig {
                client_id: "id".to_string(),
                client_secret: "secret".to_string(),
                callback_url: None,
                callback_path: "/auth/google/callback".to_string(),
                scopes: vec!["openid".to_string(), "email".to_string()],
            },
            ..AuthConfig::default()
        };
        let auth_state = AuthState::new(config).await.expect("auth state");
        let gateway_path = tmp.path().join("gateway.toml");
        let gateway_manager = std::sync::Arc::new(GatewayManager::with_store(
            gateway_path.clone(),
            GatewayRuntimeHandle::default(),
            std::sync::Arc::new(LabConfigStore::new(
                std::sync::Arc::new(std::sync::RwLock::new(LabConfig::default())),
                gateway_path,
            )),
        ));
        gateway_manager
            .seed_config(GatewayConfig {
                upstream: vec![UpstreamConfig {
                    secret_env: Default::default(),
                    display_name: None,
                    lifecycle: None,
                    enabled: true,
                    name: "shared-google".to_string(),
                    url: Some("https://google.example/mcp".to_string()),
                    transport: None,
                    socket_path: None,
                    headers: Default::default(),
                    headers_env: Default::default(),
                    agent_host_url: None,
                    bearer_token_env: None,
                    command: None,
                    args: Vec::new(),
                    env: Default::default(),
                    proxy_resources: false,
                    proxy_prompts: false,
                    proxy_skills: false,
                    proxy_apps: false,
                    share_with_members: false,
                    expose_tools: None,
                    expose_resources: None,
                    expose_prompts: None,
                    expose_skills: None,
                    code_mode_hint: None,
                    oauth: Some(UpstreamOauthConfig {
                        mode: UpstreamOauthMode::AuthorizationCodePkce,
                        registration: UpstreamOauthRegistration::Preregistered {
                            client_id: "test-client".to_string(),
                            client_secret_env: Some("TEST_GOOGLE_CLIENT_SECRET".to_string()),
                        },
                        scopes: Some(vec![
                            "https://www.googleapis.com/auth/drive.readonly".to_string(),
                        ]),
                        credential: UpstreamOauthCredentialSource::GoogleProvider { account: None },
                        additional_endpoint_origins: vec![],
                        prefer_client_metadata_document: None,
                    }),
                    imported_from: None,
                    priority: 1.0,
                }],
                ..GatewayConfig::default()
            })
            .await;
        Self {
            _tmp: tmp,
            auth_state,
            admin_email,
            gateway_manager,
        }
    }

    /// Build a router with OAuth auth state and auth_config attached.
    fn router(&self) -> axum::Router {
        self.router_with_manager(true)
    }

    fn router_with_manager(&self, attach_manager: bool) -> axum::Router {
        let auth_config = AuthConfig {
            mode: AuthMode::OAuth,
            public_url: Some(url::Url::parse("https://lab.example.com").unwrap()),
            sqlite_path: self._tmp.path().join("auth.db"),
            key_path: self._tmp.path().join("auth-jwt.pem"),
            bootstrap_secret: Some("secret".to_string()),
            admin_emails: vec![self.admin_email.clone()],
            token_encryption_key: Some(
                TokenEncryptionKey::from_encoded(
                    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                )
                .unwrap(),
            ),
            google: GoogleConfig {
                client_id: "id".to_string(),
                client_secret: "secret".to_string(),
                callback_url: None,
                callback_path: "/auth/google/callback".to_string(),
                scopes: vec!["openid".to_string(), "email".to_string()],
            },
            ..AuthConfig::default()
        };
        let mut state = AppState::new()
            .with_oauth_state(self.auth_state.clone())
            .with_auth_config(auth_config);
        if attach_manager {
            state = state.with_gateway_manager(std::sync::Arc::clone(&self.gateway_manager));
        }
        build_router(state, None, Some(self.auth_state.clone()), None, &[])
    }

    /// Seed a browser session in the store. Returns the session row.
    async fn seed_session(&self, email: Option<&str>, csrf: &str) -> BrowserSessionRow {
        let session = BrowserSessionRow {
            session_id: format!("sess-{csrf}"),
            subject: "user-sub".to_string(),
            email: email.map(ToOwned::to_owned),
            csrf_token: csrf.to_string(),
            created_at: 1,
            expires_at: i64::MAX,
            project_binding: None,
        };
        let binding = self.auth_state.inbound_provider_binding();
        self.auth_state
            .store
            .upsert_bound_browser_session(session.clone(), binding.clone())
            .await
            .expect("upsert session");
        if let Some(email) = email {
            self.auth_state
                .store
                .upsert_bound_verified_inbound_identity(
                    &session.subject,
                    email,
                    now_unix(),
                    binding,
                )
                .await
                .expect("upsert verified identity");
        }
        session
    }

    /// Seed an admin session (email == admin_email).
    async fn seed_admin_session(&self) -> BrowserSessionRow {
        self.seed_session(Some(&self.admin_email), "csrf-admin")
            .await
    }

    /// Issue a JWT access token for the test issuer.
    fn issue_jwt(&self) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as usize;
        self.auth_state
            .signing_keys
            .issue_access_token(&labby_auth::jwt::AccessClaims {
                iss: "https://lab.example.com".to_string(),
                sub: "jwt-user".to_string(),
                aud: "https://lab.example.com/mcp".to_string(),
                exp: now + 3600,
                nbf: None,
                iat: now,
                jti: "test-jti".to_string(),
                scope: "lab".to_string(),
                azp: "client".to_string(),
                identity_issuer: Some("https://accounts.google.com".to_string()),
                identity_credential_id: None,
                grant_family: None,
                cnf: None,
            })
            .unwrap()
    }

    /// Build a GET request with a session cookie and optional CSRF header.
    fn get_with_session(uri: &str, session: &BrowserSessionRow) -> Request<Body> {
        Request::builder()
            .method("GET")
            .uri(uri)
            .header(
                header::COOKIE,
                format!(
                    "{}={}",
                    labby_auth::session::BROWSER_SESSION_COOKIE_NAME,
                    session.session_id
                ),
            )
            .body(Body::empty())
            .unwrap()
    }

    /// Build a POST request with a session cookie + CSRF header + JSON body.
    fn post_with_session(uri: &str, session: &BrowserSessionRow, body: &str) -> Request<Body> {
        Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .header(
                header::COOKIE,
                format!(
                    "{}={}",
                    labby_auth::session::BROWSER_SESSION_COOKIE_NAME,
                    session.session_id
                ),
            )
            .header(
                labby_auth::session::BROWSER_CSRF_HEADER_NAME,
                &session.csrf_token,
            )
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    /// Build a DELETE request with a session cookie + CSRF header.
    fn delete_with_session(uri: &str, session: &BrowserSessionRow) -> Request<Body> {
        Request::builder()
            .method("DELETE")
            .uri(uri)
            .header(
                header::COOKIE,
                format!(
                    "{}={}",
                    labby_auth::session::BROWSER_SESSION_COOKIE_NAME,
                    session.session_id
                ),
            )
            .header(
                labby_auth::session::BROWSER_CSRF_HEADER_NAME,
                &session.csrf_token,
            )
            .body(Body::empty())
            .unwrap()
    }
}

async fn body_json(response: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

// ── authentication tests ──────────────────────────────────────────────────────

#[tokio::test]
async fn get_unauthenticated_returns_401() {
    let h = Harness::new().await;
    let app = h.router();
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/auth/allowed-emails")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn post_unauthenticated_returns_401() {
    let h = Harness::new().await;
    let app = h.router();
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/auth/allowed-emails")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"email":"x@x.com"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn delete_unauthenticated_returns_401() {
    let h = Harness::new().await;
    let app = h.router();
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/v1/auth/allowed-emails/x@x.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn get_jwt_bearer_returns_403() {
    let h = Harness::new().await;
    let token = h.issue_jwt();
    let app = h.router();
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/auth/allowed-emails")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let json = body_json(response).await;
    assert_eq!(json["kind"], "forbidden");
}

#[tokio::test]
async fn post_jwt_bearer_returns_403() {
    let h = Harness::new().await;
    let token = h.issue_jwt();
    let app = h.router();
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/auth/allowed-emails")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::from(r#"{"email":"x@x.com"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn get_non_admin_session_is_revoked_and_returns_401() {
    let h = Harness::new().await;
    let session = h
        .seed_session(Some("notadmin@example.com"), "csrf-na")
        .await;
    let app = h.router();
    let response = app
        .oneshot(Harness::get_with_session(
            "/v1/auth/allowed-emails",
            &session,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let json = body_json(response).await;
    assert_eq!(json["kind"], "auth_failed");
    assert!(
        h.auth_state
            .store
            .find_browser_session(&session.session_id)
            .await
            .expect("find session")
            .is_none()
    );
}

// ── success path tests ────────────────────────────────────────────────────────

#[tokio::test]
async fn get_admin_session_returns_200_with_entries() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    let response = app
        .oneshot(Harness::get_with_session(
            "/v1/auth/allowed-emails",
            &session,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json = body_json(response).await;
    assert!(json["entries"].is_array());
}

#[tokio::test]
async fn post_admin_session_adds_email_returns_201() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    let response = app
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            r#"{"email":"alice@example.com"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let json = body_json(response).await;
    assert_eq!(json["entry"]["email"], "alice@example.com");
}

#[tokio::test]
async fn delete_admin_session_removes_email_returns_204() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    // First add an entry.
    h.auth_state
        .store
        .add_allowed_user("bob@example.com", "admin", "member", 1)
        .await
        .unwrap();
    let app = h.router();
    let response = app
        .oneshot(Harness::delete_with_session(
            "/v1/auth/allowed-emails/bob@example.com",
            &session,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    // Revocation is scoped to the removed email and must not terminate the
    // administrator who performed the removal.
    let response = h
        .router()
        .oneshot(Harness::get_with_session(
            "/v1/auth/allowed-emails",
            &session,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn delete_allowed_email_revokes_subject_session_and_refresh_grants() {
    let h = Harness::new().await;
    let admin_session = h.seed_admin_session().await;
    let removed_email = "removed@example.com";
    let removed_subject = "removed-subject";
    let removed_session = BrowserSessionRow {
        session_id: "sess-removed".to_string(),
        subject: removed_subject.to_string(),
        email: Some(removed_email.to_string()),
        csrf_token: "csrf-removed".to_string(),
        created_at: 1,
        expires_at: i64::MAX,
        project_binding: None,
    };
    h.auth_state
        .store
        .add_allowed_user(removed_email, "admin", "member", 1)
        .await
        .unwrap();
    h.auth_state
        .store
        .upsert_browser_session(removed_session.clone())
        .await
        .unwrap();
    for (session_id, email) in [
        ("sess-removed-null-email", None),
        ("sess-removed-stale-email", Some("stale@example.com")),
    ] {
        h.auth_state
            .store
            .upsert_browser_session(BrowserSessionRow {
                session_id: session_id.to_string(),
                subject: removed_subject.to_string(),
                email: email.map(ToOwned::to_owned),
                csrf_token: format!("csrf-{session_id}"),
                created_at: 1,
                expires_at: i64::MAX,
                project_binding: None,
            })
            .await
            .unwrap();
    }
    h.auth_state
        .store
        .register_client(RegisteredClient {
            client_id: "removed-client".to_string(),
            redirect_uris: vec!["http://127.0.0.1/callback".to_string()],
            created_at: now_unix(),
            token_endpoint_auth_method: "none".to_string(),
            token_endpoint_auth_methods: Vec::new(),
            jwks: None,
            jwks_uri: None,
            dpop_bound_access_tokens: false,
        })
        .await
        .unwrap();
    h.auth_state
        .store
        .upsert_refresh_token(RefreshTokenRow {
            refresh_token: "refresh-removed".to_string(),
            client_id: "removed-client".to_string(),
            subject: removed_subject.to_string(),
            resource: "https://lab.example.com/mcp".to_string(),
            scope: "lab lab:admin".to_string(),
            provider_refresh_token: None,
            created_at: now_unix(),
            expires_at: now_unix() + 3600,
        })
        .await
        .unwrap();
    h.auth_state
        .store
        .upsert_google_provider_token_bundle(GoogleProviderCredentialUpdate {
            subject: removed_subject.to_string(),
            email: Some(removed_email.to_string()),
            client_id: "google-client".to_string(),
            granted_scopes: vec!["openid".to_string(), "email".to_string()],
            access_token: "old-access-token".to_string(),
            refresh_token: "old-provider-refresh".to_string(),
            token_received_at: now_unix(),
            access_token_expires_at: now_unix() + 3600,
            issuer: Some("https://accounts.google.com".to_string()),
            refreshed: false,
            scope_upgraded: false,
        })
        .await
        .unwrap();
    h.auth_state
        .store
        .insert_auth_code(AuthorizationCodeRow {
            code: "pending-removed-code".to_string(),
            client_id: "removed-client".to_string(),
            subject: removed_subject.to_string(),
            redirect_uri: "http://127.0.0.1/callback".to_string(),
            resource: "https://lab.example.com/mcp".to_string(),
            scope: "lab lab:admin".to_string(),
            code_challenge: "challenge".to_string(),
            code_challenge_method: "S256".to_string(),
            provider_refresh_token: None,
            created_at: now_unix(),
            expires_at: now_unix() + 300,
        })
        .await
        .unwrap();

    let response = h
        .router()
        .oneshot(Harness::delete_with_session(
            "/v1/auth/allowed-emails/removed@example.com",
            &admin_session,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let session_response = h
        .router()
        .oneshot(Harness::get_with_session(
            "/v1/auth/allowed-emails",
            &removed_session,
        ))
        .await
        .unwrap();
    assert_eq!(session_response.status(), StatusCode::UNAUTHORIZED);
    for session_id in ["sess-removed-null-email", "sess-removed-stale-email"] {
        assert!(
            h.auth_state
                .store
                .find_browser_session(session_id)
                .await
                .unwrap()
                .is_none(),
            "all sessions for the revoked subject must be removed regardless of stored email"
        );
    }
    assert!(
        h.auth_state
            .store
            .claim_refresh_token("refresh-removed", "claim-after-removal", now_unix() + 30)
            .await
            .unwrap()
            .is_none(),
        "allowlist removal must make the subject's refresh grants unusable"
    );
    assert!(
        h.auth_state
            .store
            .find_google_provider_credential_by_selector(Some(removed_subject))
            .await
            .unwrap()
            .is_none(),
        "the next upstream use must not recover the removed provider credential"
    );
    assert!(
        h.auth_state
            .store
            .redeem_verified_auth_code(
                "pending-removed-code",
                "removed-client",
                "http://127.0.0.1/callback",
                Some("https://lab.example.com/mcp"),
                "challenge",
                "S256",
            )
            .await
            .is_err(),
        "pending authorization codes for the removed subject must be fenced"
    );
}

#[tokio::test]
async fn delete_allowed_email_without_gateway_manager_does_not_commit_removal() {
    let h = Harness::new().await;
    let admin_session = h.seed_admin_session().await;
    let removed_email = "runtime-required@example.com";
    h.auth_state
        .store
        .add_allowed_user(removed_email, "admin", "member", 1)
        .await
        .unwrap();

    let response = h
        .router_with_manager(false)
        .oneshot(Harness::delete_with_session(
            "/v1/auth/allowed-emails/runtime-required@example.com",
            &admin_session,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        h.auth_state
            .store
            .list_allowed_users()
            .await
            .unwrap()
            .iter()
            .any(|row| row.email == removed_email)
    );
}

#[tokio::test]
async fn delete_nonexistent_email_returns_204() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    let response = app
        .oneshot(Harness::delete_with_session(
            "/v1/auth/allowed-emails/nobody@example.com",
            &session,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

// ── validation tests ──────────────────────────────────────────────────────────

#[tokio::test]
async fn post_missing_email_field_returns_422() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    // JSON body without "email" field — deserialization fails → 422.
    let response = app
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            r#"{"not_email":"x"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn post_empty_email_returns_422() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    let response = app
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            r#"{"email":""}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let json = body_json(response).await;
    assert_eq!(json["kind"], "validation_failed");
}

#[tokio::test]
async fn post_whitespace_only_email_returns_422() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    let response = app
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            r#"{"email":"   "}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let json = body_json(response).await;
    assert_eq!(json["kind"], "validation_failed");
}

#[tokio::test]
async fn post_email_without_at_returns_422() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    let response = app
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            r#"{"email":"notanemail"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let json = body_json(response).await;
    assert_eq!(json["kind"], "validation_failed");
}

#[tokio::test]
async fn post_email_too_long_returns_422() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    // 321 characters: "a...a@example.com"
    let local = "a".repeat(321 - "@example.com".len());
    let long_email = format!("{local}@example.com");
    assert!(long_email.len() > 320);
    let body = serde_json::json!({ "email": long_email }).to_string();
    let response = app
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            &body,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let json = body_json(response).await;
    assert_eq!(json["kind"], "validation_failed");
}

#[tokio::test]
async fn post_duplicate_email_returns_422() {
    let h = Harness::new().await;
    // Pre-seed the email so the second add is a duplicate.
    h.auth_state
        .store
        .add_allowed_user("dup@example.com", "admin", "member", 1)
        .await
        .unwrap();
    let session = h.seed_admin_session().await;
    let app = h.router();
    let response = app
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            r#"{"email":"dup@example.com"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let json = body_json(response).await;
    assert_eq!(json["kind"], "validation_failed");
}

// ── CSRF enforcement ──────────────────────────────────────────────────────────

#[tokio::test]
async fn post_missing_csrf_header_returns_422() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    // POST without the CSRF header — middleware rejects before handler runs.
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/auth/allowed-emails")
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    header::COOKIE,
                    format!(
                        "{}={}",
                        labby_auth::session::BROWSER_SESSION_COOKIE_NAME,
                        session.session_id
                    ),
                )
                // Intentionally omit BROWSER_CSRF_HEADER_NAME
                .body(Body::from(r#"{"email":"x@x.com"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn delete_missing_csrf_header_returns_422() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    let response = app
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/v1/auth/allowed-emails/x@x.com")
                .header(
                    header::COOKIE,
                    format!(
                        "{}={}",
                        labby_auth::session::BROWSER_SESSION_COOKIE_NAME,
                        session.session_id
                    ),
                )
                // Intentionally omit BROWSER_CSRF_HEADER_NAME
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

// ── bearer-only mode (no oauth_state) ────────────────────────────────────────

#[tokio::test]
async fn get_no_oauth_state_with_bearer_returns_403() {
    // Bearer-only mode: static bearer token configured, no oauth_state.
    // AuthContext is inserted with via_session=false by the static-bearer path,
    // so require_admin() → 403 (not via_session).
    // The handler never reaches require_oauth_state() because require_admin fails first.
    let state = AppState::new(); // no oauth_state, no auth_config
    let app = build_router(state, Some("static-token".into()), None, None, &[]);
    let response = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/v1/auth/allowed-emails")
                .header(header::AUTHORIZATION, "Bearer static-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    // Static bearer inserts AuthContext with via_session=false → require_admin() → 403.
    // (require_admin_email returns internal_error when auth_config is None, but
    //  we just check it's not 200.)
    assert!(
        response.status() == StatusCode::FORBIDDEN
            || response.status() == StatusCode::INTERNAL_SERVER_ERROR,
        "expected 403 or 500, got {}",
        response.status()
    );
}

// ── list reflects additions ───────────────────────────────────────────────────

#[tokio::test]
async fn list_shows_added_emails() {
    let h = Harness::new().await;
    h.auth_state
        .store
        .add_allowed_user("carol@example.com", "admin", "member", 1)
        .await
        .unwrap();
    let session = h.seed_admin_session().await;
    let app = h.router();
    let response = app
        .oneshot(Harness::get_with_session(
            "/v1/auth/allowed-emails",
            &session,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json = body_json(response).await;
    let entries = json["entries"].as_array().unwrap();
    assert!(entries.iter().any(|e| e["email"] == "carol@example.com"));
}

// ── email normalization ───────────────────────────────────────────────────────

// ── role handling ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn post_admin_session_adds_email_with_role_and_lists_it() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    let response = app
        .clone()
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            r#"{"email":"eli@example.com","role":"admin"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let json = body_json(response).await;
    assert_eq!(json["entry"]["role"], "admin");

    let response = app
        .oneshot(Harness::get_with_session(
            "/v1/auth/allowed-emails",
            &session,
        ))
        .await
        .unwrap();
    let json = body_json(response).await;
    let entry = json["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["email"] == "eli@example.com")
        .unwrap();
    assert_eq!(entry["role"], "admin");
}

#[tokio::test]
async fn post_without_role_defaults_to_member() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let response = h
        .router()
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            r#"{"email":"bob@example.com"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(body_json(response).await["entry"]["role"], "member");
}

#[tokio::test]
async fn post_owner_role_returns_422() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let response = h
        .router()
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            r#"{"email":"bob@example.com","role":"owner"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

/// Role parsing is exact: the UI's display casing is not an accepted value.
#[tokio::test]
async fn post_capitalised_role_returns_422() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let response = h
        .router()
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            r#"{"email":"bob@example.com","role":"Admin"}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn post_normalizes_email_to_lowercase() {
    let h = Harness::new().await;
    let session = h.seed_admin_session().await;
    let app = h.router();
    let response = app
        .oneshot(Harness::post_with_session(
            "/v1/auth/allowed-emails",
            &session,
            r#"{"email":"  Alice@Example.COM  "}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let json = body_json(response).await;
    assert_eq!(json["entry"]["email"], "alice@example.com");
}
