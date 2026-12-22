//! Refreshing a sign-in that came through the operator's Linear MCP upstream.
//! All identities and tokens here are made up.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use tower::util::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::authorize::tests::test_auth_state_with_registered_client;
use crate::linear::LINEAR_ISSUER;
use crate::linear_mcp::tests::{mock_provider, test_key};
use crate::oauth_provider::{InboundProviderRuntime, UpstreamGrant};
use crate::state::AuthState;
use crate::types::{RefreshTokenRow, TokenResponse};
use crate::upstream::manager::UpstreamOauthManager;
use crate::util::now_unix;

const WORKSPACE: &str = "2a5332a8-b7a7-465e-aaae-fc59f8e65566";
const USER: &str = "c71908ed-cbbe-4563-accb-ad5cd0fe26ea";
const OTHER_USER: &str = "0b6d6c44-7d0c-4a53-8a0e-5f6b1a3c9d21";
const EMAIL: &str = "teammate@example.com";
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

/// What the Notification Worker stand-in answers right now.
#[derive(Clone)]
struct Answers {
    user: &'static str,
    email: &'static str,
    /// The token endpoint's answer to a refresh, when it is not new tokens.
    refresh_failure: Option<(u16, &'static str)>,
    /// `get_user` fails when false.
    lookup: bool,
    refreshes: usize,
    lookups: usize,
}

struct Fixture {
    state: AuthState,
    answers: Arc<Mutex<Answers>>,
    _worker: MockServer,
}

impl Fixture {
    /// A user who signed in `age` seconds ago with `scope`, and whose worker
    /// access token is due for renewal.
    async fn signed_in(age: i64, scope: &str) -> Self {
        let answers = Arc::new(Mutex::new(Answers {
            user: USER,
            email: EMAIL,
            refresh_failure: None,
            lookup: true,
            refreshes: 0,
            lookups: 0,
        }));
        let worker = worker(Arc::clone(&answers)).await;
        let base = test_auth_state_with_registered_client().await;
        base.store
            .activate_inbound_provider("linear", LINEAR_ISSUER, "linear-refresh", now_unix())
            .await
            .unwrap();
        let mut config = (*base.config).clone();
        config.admin_emails = vec!["admin@example.com".into()];
        if scope.contains("lab:admin") {
            config.admin_emails.push(EMAIL.into());
        }
        let provider = mock_provider(&worker.uri(), WORKSPACE);
        provider
            .mcp
            .as_ref()
            .unwrap()
            .save_grant(
                &base.store,
                &subject(USER),
                scope,
                UpstreamGrant {
                    client_id: "worker-client".into(),
                    issuer: Some(worker.uri()),
                    token: serde_json::json!({
                        "access_token": "worker-access-0", "token_type": "Bearer",
                        "refresh_token": "worker-refresh-0", "expires_in": 1,
                    }),
                },
            )
            .await
            .unwrap();
        let generation = base
            .store
            .inbound_provider_state()
            .await
            .unwrap()
            .generation;
        let state = AuthState::for_tests_with_provider(
            config,
            base.store.clone(),
            (*base.signing_keys).clone(),
            InboundProviderRuntime::Linear(Box::new(provider)),
            generation,
        );
        state
            .store
            .add_allowed_user(EMAIL, "admin", "member", now_unix())
            .await
            .unwrap();
        state
            .store
            .upsert_verified_inbound_identity(
                LINEAR_ISSUER,
                &subject(USER),
                EMAIL,
                now_unix() - age,
            )
            .await
            .unwrap();
        let fixture = Self {
            state,
            answers,
            _worker: worker,
        };
        fixture.add_refresh_token("refresh-0", scope).await;
        fixture
    }

    /// Give the auth state the gateway's manager for `linear-qa`.
    fn with_gateway(self) -> Self {
        let upstream = serde_json::from_value(serde_json::json!({
            "name": "linear-qa",
            "url": format!("{}/mcp", self._worker.uri()),
            "oauth": {
                "mode": "authorization_code_pkce",
                "registration": {"strategy": "dynamic"},
            },
        }))
        .unwrap();
        let manager = UpstreamOauthManager::new(
            self.state.store.clone(),
            test_key(),
            upstream,
            "https://labby.example/auth/upstream/callback".into(),
        );
        assert!(
            self.state
                .set_upstream_oauth_managers(Arc::new(move |name| {
                    (name == "linear-qa").then(|| manager.clone())
                }))
        );
        self
    }

    async fn add_refresh_token(&self, token: &str, scope: &str) {
        self.state
            .store
            .upsert_refresh_token(RefreshTokenRow {
                refresh_token: token.into(),
                client_id: "client".into(),
                subject: subject(USER),
                resource: "https://lab.example.com/mcp".into(),
                scope: scope.into(),
                provider_refresh_token: None,
                created_at: now_unix(),
                expires_at: now_unix() + 30 * DAY,
            })
            .await
            .unwrap();
    }

    fn answer(&self, change: impl FnOnce(&mut Answers)) {
        change(&mut self.answers.lock().unwrap());
    }

    /// Spend `token`: the new tokens, or the refusal's status and OAuth error.
    async fn refresh(&self, token: &str) -> Result<TokenResponse, (StatusCode, String)> {
        let response = crate::routes::router(self.state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/token")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!(
                        "grant_type=refresh_token&refresh_token={token}&client_id=client"
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        if status.is_success() {
            return Ok(serde_json::from_slice(&body).unwrap());
        }
        let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
        Err((status, error["error"].as_str().unwrap().to_string()))
    }

    async fn verified(&self) -> Option<(String, i64)> {
        self.state
            .store
            .current_verified_inbound_identity(LINEAR_ISSUER, &subject(USER))
            .await
            .unwrap()
    }

    async fn holds(&self, token: &str) -> bool {
        self.state
            .store
            .find_refresh_token(token)
            .await
            .unwrap()
            .is_some()
    }
}

fn subject(user: &str) -> String {
    format!("{WORKSPACE}:{user}")
}

fn reauth() -> (StatusCode, String) {
    (StatusCode::UNAUTHORIZED, "oauth_needs_reauth".to_string())
}

/// A Notification Worker stand-in that renews grants and answers `get_user`.
async fn worker(answers: Arc<Mutex<Answers>>) -> MockServer {
    let server = MockServer::start().await;
    let origin = server.uri();
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": origin,
            "authorization_endpoint": format!("{origin}/authorize"),
            "token_endpoint": format!("{origin}/token"),
            "registration_endpoint": format!("{origin}/register"),
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
        })))
        .mount(&server)
        .await;
    let on_token = Arc::clone(&answers);
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(move |request: &wiremock::Request| {
            let mut answers = on_token.lock().unwrap();
            let form = String::from_utf8_lossy(&request.body).into_owned();
            // Each refresh token works once, as the real worker's do.
            let current = format!("refresh_token=worker-refresh-{}", answers.refreshes);
            if let Some((status, error)) = answers.refresh_failure {
                return ResponseTemplate::new(status)
                    .set_body_json(serde_json::json!({"error": error}));
            }
            if !form.split('&').any(|field| field == current) {
                return ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({"error": "invalid_grant"}));
            }
            answers.refreshes += 1;
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": format!("worker-access-{}", answers.refreshes),
                "token_type": "Bearer",
                "refresh_token": format!("worker-refresh-{}", answers.refreshes),
                "expires_in": 3600,
            }))
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(move |request: &wiremock::Request| {
            let mut answers = answers.lock().unwrap();
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let bearer = format!("Bearer worker-access-{}", answers.refreshes);
            if request
                .headers
                .get("authorization")
                .is_none_or(|value| value != bearer.as_str())
            {
                return ResponseTemplate::new(401);
            }
            let result = match body["method"].as_str() {
                Some("initialize") => serde_json::json!({
                    "protocolVersion": body["params"]["protocolVersion"],
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "worker", "version": "1"},
                }),
                Some("tools/call") => {
                    answers.lookups += 1;
                    if !answers.lookup {
                        return ResponseTemplate::new(503);
                    }
                    let user = serde_json::json!({
                        "id": answers.user, "email": answers.email, "name": "Fixture",
                    });
                    serde_json::json!({"content": [{"type": "text", "text": user.to_string()}]})
                }
                _ => return ResponseTemplate::new(202),
            };
            ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"jsonrpc": "2.0", "id": body["id"], "result": result}),
            )
        })
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_day_old_sign_in_renews_while_linear_still_vouches_for_the_user() {
    for scope in ["lab", "lab lab:admin"] {
        let fixture = Fixture::signed_in(DAY + HOUR, scope).await.with_gateway();
        let renewed = fixture.refresh("refresh-0").await.unwrap();
        assert_eq!(renewed.scope, scope);
        let (email, verified_at) = fixture.verified().await.unwrap();
        assert_eq!(email, EMAIL);
        assert!(verified_at > now_unix() - 60, "{scope}: {verified_at}");
        // The next hourly refresh works from the fresh check without a lookup.
        fixture
            .refresh(&renewed.refresh_token.unwrap())
            .await
            .unwrap();
        let answers = fixture.answers.lock().unwrap();
        assert_eq!((answers.refreshes, answers.lookups), (1, 1), "{scope}");
    }
}

#[tokio::test]
async fn a_refresh_token_unused_for_days_still_renews_after_a_recheck() {
    let fixture = Fixture::signed_in(13 * HOUR, "lab").await.with_gateway();
    let renewed = fixture.refresh("refresh-0").await.unwrap();
    let row = fixture
        .state
        .store
        .find_refresh_token(&renewed.refresh_token.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(row.expires_at > now_unix() + 29 * DAY);
}

#[tokio::test]
async fn a_recent_sign_in_renews_without_asking_linear() {
    let fixture = Fixture::signed_in(11 * HOUR, "lab").await.with_gateway();
    fixture.refresh("refresh-0").await.unwrap();
    let answers = fixture.answers.lock().unwrap();
    assert_eq!((answers.refreshes, answers.lookups), (0, 0));
}

#[tokio::test]
async fn a_day_old_sign_in_ends_when_nothing_vouches_for_the_user() {
    // The worker ended the grant: revoked, 30 days old, or no longer a member.
    let ended = Fixture::signed_in(DAY + HOUR, "lab").await.with_gateway();
    ended.answer(|answers| answers.refresh_failure = Some((400, "invalid_grant")));
    // The shared admin credential now belongs to another admin.
    let other = Fixture::signed_in(DAY + HOUR, "lab lab:admin")
        .await
        .with_gateway();
    other.answer(|answers| answers.user = OTHER_USER);
    // The gateway no longer has the upstream.
    let removed = Fixture::signed_in(DAY + HOUR, "lab").await;
    for (name, fixture) in [("ended", ended), ("other", other), ("removed", removed)] {
        assert_eq!(
            fixture.refresh("refresh-0").await.unwrap_err(),
            reauth(),
            "{name}"
        );
        assert_eq!(fixture.verified().await, None, "{name}");
        assert!(!fixture.holds("refresh-0").await, "{name}");
    }
}

#[tokio::test]
async fn another_users_grant_does_not_extend_a_sign_in_that_is_still_good() {
    let fixture = Fixture::signed_in(13 * HOUR, "lab lab:admin")
        .await
        .with_gateway();
    fixture.answer(|answers| answers.user = OTHER_USER);
    let before = fixture.verified().await;
    fixture.refresh("refresh-0").await.unwrap();
    assert_eq!(fixture.verified().await, before);
}

#[tokio::test]
async fn a_client_without_its_own_grant_renews_on_the_users_admin_grant() {
    let fixture = Fixture::signed_in(DAY + HOUR, "lab lab:admin")
        .await
        .with_gateway();
    fixture.add_refresh_token("refresh-lab", "lab").await;
    fixture.refresh("refresh-lab").await.unwrap();
    fixture.refresh("refresh-0").await.unwrap();
}

#[tokio::test]
async fn an_outage_neither_extends_nor_ends_a_sign_in() {
    let outages: [fn(&mut Answers); 2] = [
        |answers| answers.lookup = false,
        |answers| answers.refresh_failure = Some((503, "temporarily_unavailable")),
    ];
    for outage in outages {
        // Inside the day the refresh goes on as before.
        let recent = Fixture::signed_in(13 * HOUR, "lab").await.with_gateway();
        recent.answer(outage);
        let before = recent.verified().await;
        recent.refresh("refresh-0").await.unwrap();
        assert_eq!(recent.verified().await, before);

        // Past it no token is issued, and the refresh token waits for the answer.
        let old = Fixture::signed_in(DAY + HOUR, "lab").await.with_gateway();
        old.answer(outage);
        assert_eq!(
            old.refresh("refresh-0").await.unwrap_err(),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error".to_string()
            )
        );
        assert!(old.holds("refresh-0").await);
        old.answer(|answers| {
            answers.lookup = true;
            answers.refresh_failure = None;
        });
        // The gateway holds a failed renewal for a while before it tries again.
        if old.answers.lock().unwrap().lookups > 0 {
            old.refresh("refresh-0").await.unwrap();
        }
    }
}

#[tokio::test]
async fn a_recheck_applies_the_policy_to_the_email_linear_has_now() {
    let fixture = Fixture::signed_in(13 * HOUR, "lab").await.with_gateway();
    fixture.answer(|answers| answers.email = "renamed@elsewhere.example");
    assert_eq!(fixture.refresh("refresh-0").await.unwrap_err(), reauth());
    assert_eq!(fixture.verified().await, None);
}

#[tokio::test]
async fn a_recheck_cannot_bring_back_a_revoked_identity_or_undo_a_newer_sign_in() {
    let fixture = Fixture::signed_in(DAY + HOUR, "lab").await;
    let binding = fixture.state.inbound_provider_binding();
    let store = &fixture.state.store;
    let signed_in_at = fixture.verified().await.unwrap().1;
    store
        .reverify_inbound_identity(&subject(USER), "old@example.com", signed_in_at, &binding)
        .await
        .unwrap();
    assert_eq!(
        fixture.verified().await,
        Some((EMAIL.to_string(), signed_in_at))
    );
    store
        .revoke_inbound_identity(LINEAR_ISSUER, &subject(USER))
        .await
        .unwrap();
    store
        .reverify_inbound_identity(&subject(USER), EMAIL, now_unix(), &binding)
        .await
        .unwrap();
    assert_eq!(fixture.verified().await, None);
}
