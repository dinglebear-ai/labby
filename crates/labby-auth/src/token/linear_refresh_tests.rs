//! Refreshing a sign-in that came through the operator's Linear MCP upstream.
//! All identities and tokens here are made up.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    /// The token endpoint's whole answer, when it is not JSON as expected.
    raw_token: Option<(u16, &'static str)>,
    /// How long the token endpoint takes after it renewed the grant.
    token_delay: Duration,
    /// Access tokens numbered lower than this get a 401, expired or not.
    accepted_from: usize,
    /// Whether that 401 carries a `WWW-Authenticate` header.
    challenge: bool,
    /// The whole answer to `get_user`.
    raw_lookup: Option<ResponseTemplate>,
    /// `get_user` fails when false.
    lookup: bool,
    /// How long `get_user` takes.
    delay: Duration,
    refreshes: usize,
    lookups: usize,
}

struct Fixture {
    /// Its own, because renewals of one grant wait for each other throughout
    /// the process.
    upstream: String,
    state: AuthState,
    answers: Arc<Mutex<Answers>>,
    manager: Arc<Mutex<Option<UpstreamOauthManager>>>,
    worker: MockServer,
}

impl Fixture {
    /// A user who signed in `age` seconds ago with `scope`, and whose worker
    /// access token is due for renewal.
    async fn signed_in(age: i64, scope: &str) -> Self {
        let answers = Arc::new(Mutex::new(Answers {
            user: USER,
            email: EMAIL,
            refresh_failure: None,
            raw_token: None,
            token_delay: Duration::ZERO,
            accepted_from: 0,
            challenge: true,
            raw_lookup: None,
            lookup: true,
            delay: Duration::ZERO,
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
        static FIXTURES: AtomicUsize = AtomicUsize::new(0);
        let upstream = format!("linear-qa-{}", FIXTURES.fetch_add(1, Ordering::Relaxed));
        let mut provider = mock_provider(&worker.uri(), WORKSPACE);
        provider.mcp.as_mut().unwrap().upstream = upstream.clone();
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
            upstream,
            state,
            answers,
            manager: Arc::default(),
            worker,
        };
        fixture.add_refresh_token("refresh-0", scope).await;
        fixture
    }

    /// Give the auth state the gateway's manager for this upstream.
    fn with_gateway(self) -> Self {
        self.restart_gateway();
        let manager = Arc::clone(&self.manager);
        let upstream = self.upstream.clone();
        assert!(
            self.state
                .set_upstream_oauth_managers(Arc::new(move |name, _subject| {
                    let found = manager.lock().unwrap().clone();
                    let found = found.filter(|_| name == upstream);
                    Box::pin(async move { Ok(found) })
                }))
        );
        self
    }

    /// A new manager, which has forgotten recent failures.
    fn restart_gateway(&self) {
        self.restart_gateway_with_upstream_at("/mcp");
    }

    fn restart_gateway_with_upstream_at(&self, path: &str) {
        let upstream = serde_json::from_value(serde_json::json!({
            "name": self.upstream,
            "url": format!("{}{path}", self.worker.uri()),
            "oauth": {
                "mode": "authorization_code_pkce",
                "registration": {"strategy": "dynamic"},
            },
        }))
        .unwrap();
        *self.manager.lock().unwrap() = Some(UpstreamOauthManager::new(
            self.state.store.clone(),
            test_key(),
            upstream,
            "https://labby.example/auth/upstream/callback".into(),
        ));
    }

    /// Let `by` pass for the rechecks made so far.
    async fn wait(&self, by: Duration) {
        let InboundProviderRuntime::Linear(linear) = &*self.state.inbound_provider else {
            unreachable!()
        };
        linear.mcp.as_ref().unwrap().age_rechecks(by).await;
    }

    /// A sign-in past its 24 hours whose access token for the worker still has
    /// most of an hour left, after one renewal, and the client's next token.
    async fn overdue_with_a_live_access_token() -> (Self, String) {
        let fixture = Self::signed_in(13 * HOUR, "lab").await.with_gateway();
        let renewed = fixture.refresh("refresh-0").await.unwrap();
        fixture.verified_ago(DAY + HOUR).await;
        fixture.wait(Duration::from_secs(16)).await;
        assert_eq!(fixture.answers.lock().unwrap().refreshes, 1);
        (fixture, renewed.refresh_token.unwrap())
    }

    async fn sign_in_again(&self) {
        self.verified_ago(0).await;
    }

    /// Record that Linear last vouched for the user `age` seconds ago.
    async fn verified_ago(&self, age: i64) {
        self.state
            .store
            .upsert_verified_inbound_identity(
                LINEAR_ISSUER,
                &subject(USER),
                EMAIL,
                now_unix() - age,
            )
            .await
            .unwrap();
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

fn try_again() -> (StatusCode, String) {
    (
        StatusCode::TOO_MANY_REQUESTS,
        "temporarily_unavailable".to_string(),
    )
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
            if let Some((status, body)) = answers.raw_token {
                return ResponseTemplate::new(status).set_body_raw(body, "application/json");
            }
            if let Some((status, error)) = answers.refresh_failure {
                return ResponseTemplate::new(status)
                    .set_body_json(serde_json::json!({"error": error}));
            }
            if !form.split('&').any(|field| field == current) {
                return ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({"error": "invalid_grant"}));
            }
            answers.refreshes += 1;
            let answer = ResponseTemplate::new(200).set_delay(answers.token_delay);
            answer.set_body_json(serde_json::json!({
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
            if answers.refreshes < answers.accepted_from
                || request
                    .headers
                    .get("authorization")
                    .is_none_or(|value| value != bearer.as_str())
            {
                let refusal = ResponseTemplate::new(401);
                return if answers.challenge {
                    refusal.insert_header("www-authenticate", "Bearer error=\"invalid_token\"")
                } else {
                    refusal
                };
            }
            let result = match body["method"].as_str() {
                Some("initialize") => serde_json::json!({
                    "protocolVersion": body["params"]["protocolVersion"],
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "worker", "version": "1"},
                }),
                Some("tools/call") => {
                    answers.lookups += 1;
                    if let Some(answer) = &answers.raw_lookup {
                        return answer.clone();
                    }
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
            let delay = if body["method"] == "tools/call" {
                answers.delay
            } else {
                Duration::ZERO
            };
            ResponseTemplate::new(200).set_delay(delay).set_body_json(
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
        for _ in 0..3 {
            assert_eq!(old.refresh("refresh-0").await.unwrap_err(), try_again());
        }
        let lookups = old.answers.lock().unwrap().lookups;
        assert!(lookups <= 1, "retries share an answer: {lookups}");
        assert!(old.holds("refresh-0").await);
        old.answer(|answers| {
            answers.lookup = true;
            answers.refresh_failure = None;
        });
        old.restart_gateway();
        old.wait(Duration::from_secs(16)).await;
        old.refresh("refresh-0").await.unwrap();
    }
}

#[tokio::test]
async fn an_outage_with_no_end_asks_the_user_to_sign_in() {
    let fixture = Fixture::signed_in(DAY + HOUR, "lab").await.with_gateway();
    fixture.answer(|answers| answers.lookup = false);
    assert_eq!(fixture.refresh("refresh-0").await.unwrap_err(), try_again());
    fixture.wait(Duration::from_mins(59)).await;
    assert_eq!(fixture.refresh("refresh-0").await.unwrap_err(), try_again());
    fixture.wait(Duration::from_mins(2)).await;
    assert_eq!(fixture.refresh("refresh-0").await.unwrap_err(), reauth());
}

#[tokio::test]
async fn an_outage_counts_only_while_it_keeps_the_user_out() {
    let fixture = Fixture::signed_in(20 * HOUR, "lab").await.with_gateway();
    fixture.answer(|answers| answers.lookup = false);
    let token = fixture.refresh("refresh-0").await.unwrap().refresh_token;
    let token = token.unwrap();
    // Linear stays down until the sign-in is past its 24 hours.
    fixture.wait(Duration::from_mins(50)).await;
    fixture.verified_ago(DAY + HOUR).await;
    assert_eq!(fixture.refresh(&token).await.unwrap_err(), try_again());
    fixture.wait(Duration::from_mins(50)).await;
    assert_eq!(fixture.refresh(&token).await.unwrap_err(), try_again());
    // The laptop sleeps, and wakes to one more failure.
    fixture.wait(Duration::from_hours(6)).await;
    assert_eq!(fixture.refresh(&token).await.unwrap_err(), try_again());
    assert!(fixture.holds(&token).await);
}

#[tokio::test]
async fn removing_a_user_ends_their_refresh_tokens() {
    let fixture = Fixture::signed_in(HOUR, "lab").await;
    fixture
        .state
        .store
        .remove_allowed_user(EMAIL)
        .await
        .unwrap();
    assert!(!fixture.holds("refresh-0").await);
    assert_eq!(fixture.verified().await, None);
}

#[tokio::test]
async fn a_second_refresh_during_a_slow_recheck_gets_the_first_ones_tokens() {
    let fixture = Fixture::signed_in(DAY + HOUR, "lab").await.with_gateway();
    // Longer than a request waits for an ordinary rotation.
    fixture.answer(|answers| answers.delay = Duration::from_secs(3));
    let (first, second) = tokio::join!(fixture.refresh("refresh-0"), fixture.refresh("refresh-0"));
    assert_eq!(first.unwrap().refresh_token, second.unwrap().refresh_token);
    assert_eq!(fixture.answers.lock().unwrap().lookups, 1);
}

#[tokio::test]
async fn a_claim_left_by_a_stopped_gateway_does_not_end_the_sign_in() {
    let fixture = Fixture::signed_in(HOUR, "lab").await;
    fixture
        .state
        .store
        .claim_bound_refresh_token("refresh-0", "stopped-gateway", now_unix() + 2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fixture.refresh("refresh-0").await.unwrap_err(), try_again());
    fixture.refresh("refresh-0").await.unwrap();
}

#[tokio::test]
async fn a_new_sign_in_or_a_revocation_during_a_recheck_wins() {
    for revoked in [false, true] {
        let fixture = Fixture::signed_in(DAY + HOUR, "lab lab:admin")
            .await
            .with_gateway();
        fixture.answer(|answers| {
            answers.delay = Duration::from_secs(1);
            if !revoked {
                answers.user = OTHER_USER;
            }
        });
        let meanwhile = async {
            while fixture.answers.lock().unwrap().lookups == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            if revoked {
                fixture
                    .state
                    .store
                    .revoke_inbound_identity(LINEAR_ISSUER, &subject(USER))
                    .await
                    .unwrap();
            } else {
                fixture.sign_in_again().await;
            }
        };
        let (refreshed, ()) = tokio::join!(fixture.refresh("refresh-0"), meanwhile);
        assert_eq!(refreshed.is_err(), revoked);
        assert_eq!(fixture.verified().await.is_none(), revoked);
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

#[tokio::test]
async fn an_access_token_dropped_early_is_renewed_once_through_the_grant() {
    let (fixture, token) = Fixture::overdue_with_a_live_access_token().await;
    fixture.answer(|answers| answers.accepted_from = 2);
    fixture.refresh(&token).await.unwrap();
    assert_eq!(fixture.answers.lock().unwrap().refreshes, 2);

    // Also when only the lookup itself asks for another token.
    let (fixture, token) = Fixture::overdue_with_a_live_access_token().await;
    let rejected = ResponseTemplate::new(401).insert_header("www-authenticate", "Bearer");
    fixture.answer(|answers| answers.raw_lookup = Some(rejected));
    assert_eq!(fixture.refresh(&token).await.unwrap_err(), try_again());
    assert_eq!(fixture.answers.lock().unwrap().refreshes, 2);

    // Also when a 401 says nothing but its status, at the lookup or before it.
    let (fixture, token) = Fixture::overdue_with_a_live_access_token().await;
    fixture.answer(|answers| answers.raw_lookup = Some(ResponseTemplate::new(401)));
    assert_eq!(fixture.refresh(&token).await.unwrap_err(), try_again());
    assert_eq!(fixture.answers.lock().unwrap().refreshes, 2);
    let (fixture, token) = Fixture::overdue_with_a_live_access_token().await;
    fixture.answer(|answers| {
        answers.accepted_from = 2;
        answers.challenge = false;
    });
    fixture.refresh(&token).await.unwrap();
    assert_eq!(fixture.answers.lock().unwrap().refreshes, 2);

    // Renewing does not help: that says nothing about the user.
    let (fixture, token) = Fixture::overdue_with_a_live_access_token().await;
    fixture.answer(|answers| answers.accepted_from = usize::MAX);
    assert_eq!(fixture.refresh(&token).await.unwrap_err(), try_again());
    assert_eq!(fixture.answers.lock().unwrap().refreshes, 2);
    assert!(fixture.holds(&token).await);
}

#[tokio::test]
async fn a_token_renewed_by_the_recheck_itself_is_not_renewed_again() {
    let fixture = Fixture::signed_in(DAY + HOUR, "lab").await.with_gateway();
    fixture.answer(|answers| answers.accepted_from = usize::MAX);
    assert_eq!(fixture.refresh("refresh-0").await.unwrap_err(), try_again());
    assert_eq!(fixture.answers.lock().unwrap().refreshes, 1);
}

#[tokio::test]
async fn a_grant_ended_before_its_access_token_expires_asks_the_user_to_sign_in() {
    let (fixture, token) = Fixture::overdue_with_a_live_access_token().await;
    fixture.answer(|answers| {
        answers.accepted_from = usize::MAX;
        answers.refresh_failure = Some((400, "invalid_grant"));
    });
    assert_eq!(fixture.refresh(&token).await.unwrap_err(), reauth());
    assert_eq!(fixture.verified().await, None);
}

#[tokio::test]
async fn a_rejected_access_token_is_renewed_only_while_it_is_the_current_one() {
    let (fixture, _) = Fixture::overdue_with_a_live_access_token().await;
    let manager = fixture.manager.lock().unwrap().clone().unwrap();
    let user = subject(USER);
    // Another caller has replaced this one.
    let stale = manager.refresh_rejected_auth_client(&user, "worker-access-0");
    assert!(!stale.await.unwrap());
    assert_eq!(fixture.answers.lock().unwrap().refreshes, 1);
    let (first, second) = tokio::join!(
        manager.refresh_rejected_auth_client(&user, "worker-access-1"),
        manager.refresh_rejected_auth_client(&user, "worker-access-1"),
    );
    first.unwrap();
    second.unwrap();
    assert_eq!(fixture.answers.lock().unwrap().refreshes, 2);
    assert_eq!(
        manager.access_token_for_subject(&user).await.unwrap(),
        "worker-access-2"
    );
}

#[tokio::test]
async fn only_an_ended_grant_ends_the_sign_in_when_a_renewal_fails() {
    for (status, body) in [
        (401, r#"{"error":"invalid_client"}"#),
        (403, "<html>denied</html>"),
        (429, r#"{"error":"slow_down"}"#),
        (503, "invalid_grant service is down"),
        (200, "{not json"),
        (200, r#"{"ok":true}"#),
    ] {
        let fixture = Fixture::signed_in(DAY + HOUR, "lab").await.with_gateway();
        fixture.answer(|answers| answers.raw_token = Some((status, body)));
        assert_eq!(
            fixture.refresh("refresh-0").await.unwrap_err(),
            try_again(),
            "{status} {body}"
        );
        assert!(fixture.holds("refresh-0").await, "{status} {body}");
    }
}

#[tokio::test]
async fn an_unusable_lookup_answer_proves_nothing_and_renews_nothing() {
    let json =
        |status, body: String| ResponseTemplate::new(status).set_body_raw(body, "application/json");
    let named = serde_json::json!({"id": USER, "email": EMAIL}).to_string();
    let result = |result: serde_json::Value| {
        // The lookup is the request after `initialize`, which has id 0.
        json(
            200,
            serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": result}).to_string(),
        )
    };
    let text = |text: &str| serde_json::json!([{"type": "text", "text": text}]);
    for (name, answer) in [
        (
            "403",
            ResponseTemplate::new(403).insert_header("www-authenticate", "Bearer"),
        ),
        ("403 with no challenge", ResponseTemplate::new(403)),
        ("429", ResponseTemplate::new(429)),
        (
            "500 that mentions a 401",
            ResponseTemplate::new(500).set_body_string("HTTP 401 Unauthorized"),
        ),
        ("malformed", json(200, "{nope".into())),
        (
            "tool error that names the user",
            result(serde_json::json!({"isError": true, "content": text(&named)})),
        ),
        (
            "no email",
            result(serde_json::json!({"content": text(&format!(r#"{{"id":"{USER}"}}"#))})),
        ),
    ] {
        let (fixture, token) = Fixture::overdue_with_a_live_access_token().await;
        fixture.answer(|answers| answers.raw_lookup = Some(answer));
        let before = fixture.verified().await;
        assert_eq!(
            fixture.refresh(&token).await.unwrap_err(),
            try_again(),
            "{name}"
        );
        assert_eq!(fixture.verified().await, before, "{name}");
        assert_eq!(fixture.answers.lock().unwrap().refreshes, 1, "{name}");
    }
}

#[tokio::test]
async fn a_grant_for_another_url_does_not_prove_the_user() {
    let fixture = Fixture::signed_in(DAY + HOUR, "lab").await.with_gateway();
    fixture.restart_gateway_with_upstream_at("/other");
    assert_eq!(fixture.refresh("refresh-0").await.unwrap_err(), reauth());
    assert_eq!(fixture.answers.lock().unwrap().lookups, 0);
}

#[tokio::test]
async fn a_gateway_that_cannot_look_up_the_grant_does_not_end_the_sign_in() {
    let fixture = Fixture::signed_in(DAY + HOUR, "lab").await;
    assert!(
        fixture
            .state
            .set_upstream_oauth_managers(Arc::new(|_, _| Box::pin(async {
                Err(crate::error::AuthError::Server("unavailable".into()))
            })))
    );
    assert_eq!(fixture.refresh("refresh-0").await.unwrap_err(), try_again());
    assert!(fixture.holds("refresh-0").await);
}

#[tokio::test]
async fn a_renewal_slower_than_the_recheck_is_kept_for_the_next_one() {
    let fixture = Fixture::signed_in(DAY + HOUR, "lab").await.with_gateway();
    fixture.answer(|answers| answers.token_delay = Duration::from_secs(12));
    assert_eq!(fixture.refresh("refresh-0").await.unwrap_err(), try_again());
    tokio::time::sleep(Duration::from_secs(4)).await;
    fixture.wait(Duration::from_secs(16)).await;
    fixture.refresh("refresh-0").await.unwrap();
    assert_eq!(fixture.answers.lock().unwrap().refreshes, 1);
}

#[tokio::test]
async fn two_clients_of_one_user_share_a_recheck() {
    let fixture = Fixture::signed_in(DAY + HOUR, "lab").await.with_gateway();
    fixture.add_refresh_token("refresh-other", "lab").await;
    fixture.answer(|answers| answers.delay = Duration::from_secs(1));
    let (first, second) = tokio::join!(
        fixture.refresh("refresh-0"),
        fixture.refresh("refresh-other")
    );
    assert_ne!(first.unwrap().refresh_token, second.unwrap().refresh_token);
    assert_eq!(fixture.answers.lock().unwrap().lookups, 1);
}

#[tokio::test]
async fn a_new_email_that_is_no_admin_keeps_member_access_only() {
    for (scope, keeps) in [("lab", true), ("lab lab:admin", false)] {
        let fixture = Fixture::signed_in(13 * HOUR, scope).await.with_gateway();
        fixture
            .state
            .store
            .add_allowed_user("renamed@example.com", "admin", "member", now_unix())
            .await
            .unwrap();
        fixture.answer(|answers| answers.email = "Renamed@Example.com");
        assert_eq!(fixture.refresh("refresh-0").await.is_ok(), keeps, "{scope}");
        let email = fixture.verified().await.map(|(email, _)| email);
        assert_eq!(email.as_deref(), keeps.then_some("renamed@example.com"));
    }
}

#[tokio::test]
async fn a_token_revoked_during_another_refresh_is_refused() {
    let fixture = Fixture::signed_in(HOUR, "lab").await;
    let store = &fixture.state.store;
    store
        .claim_bound_refresh_token("refresh-0", "other-refresh", now_unix() + 60)
        .await
        .unwrap()
        .unwrap();
    let revoke = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        store.revoke_refresh_token("refresh-0").await.unwrap();
    };
    let (refreshed, ()) = tokio::join!(fixture.refresh("refresh-0"), revoke);
    assert_eq!(
        refreshed.unwrap_err(),
        (StatusCode::BAD_REQUEST, "invalid_grant".to_string())
    );
}

#[tokio::test(flavor = "current_thread")]
async fn rechecks_log_no_token_email_or_user() {
    let _tracing_lock = crate::test_support::TRACING_TEST_LOCK.lock().await;
    let logs = crate::test_support::global_tracing_buffer();
    let echo = r#"{"error":"server_error","error_description":"for worker-refresh-0"}"#;
    for (raw_token, accepted_from) in [(None, 0), (Some((500, echo)), 0), (None, usize::MAX)] {
        let fixture = Fixture::signed_in(DAY + HOUR, "lab").await.with_gateway();
        fixture.answer(|answers| {
            answers.raw_token = raw_token;
            answers.accepted_from = accepted_from;
        });
        let refreshed = fixture.refresh("refresh-0").await;
        assert_eq!(refreshed.is_ok(), raw_token.is_none() && accepted_from == 0);
    }
    let logs = crate::test_support::captured_logs(logs);
    assert!(logs.contains("no answer about a signed-in Linear user"));
    for private in ["worker-access-", "worker-refresh-", EMAIL, USER] {
        assert!(!logs.contains(private), "{private} in {logs}");
    }
}

/// Clients are told to try again soon, but a token endpoint that just failed is
/// left alone, also when the token to renew has not expired.
#[tokio::test]
async fn a_failed_renewal_of_a_rejected_token_is_not_tried_again_at_once() {
    let (fixture, token) = Fixture::overdue_with_a_live_access_token().await;
    fixture.answer(|answers| {
        answers.accepted_from = usize::MAX;
        answers.raw_token = Some((503, "down"));
    });
    for _ in 0..3 {
        assert_eq!(fixture.refresh(&token).await.unwrap_err(), try_again());
        fixture.wait(Duration::from_secs(16)).await;
    }
    let requests = fixture.worker.received_requests().await.unwrap();
    let renewals = requests
        .iter()
        .filter(|request| request.url.path() == "/token")
        .count();
    // One worked before the token was rejected.
    assert_eq!(renewals, 2);
}
