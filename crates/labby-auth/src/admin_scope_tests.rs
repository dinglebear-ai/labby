//! Only administrators hold an `:admin` scope, whichever login they came from
//! and however the token was issued.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use tower::ServiceExt as _;

use crate::authorize::tests::test_auth_state_with_mock_google;
use crate::error::AuthError;
use crate::routes::router;
use crate::state::{AuthState, SignInGate};
use crate::types::{AuthorizationCodeRow, AuthorizationRequestRow, RefreshTokenRow, TokenResponse};
use crate::util::now_unix;

const SUBJECT: &str = "google-subject-123";
const RESOURCE: &str = "https://lab.example.com/mcp";
const ADMIN_SCOPES: &str = "lab:read lab lab:admin";

/// The access store's side of the gate: who is a platform administrator.
struct Durable {
    answer: Mutex<Result<bool, AuthError>>,
    /// Admission gives the person the account of an administrator.
    promotes: AtomicBool,
}

impl Durable {
    fn answers(&self, answer: Result<bool, AuthError>) {
        *self.answer.lock().unwrap() = answer;
    }
}

impl SignInGate for Durable {
    fn admit<'a>(
        &'a self,
        _identity: &'a crate::VerifiedIdentity,
        _email: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'a>> {
        if self.promotes.load(Ordering::Relaxed) {
            self.answers(Ok(true));
        }
        Box::pin(async { Ok(()) })
    }

    fn is_administrator<'a>(
        &'a self,
        identity: &'a crate::VerifiedIdentity,
    ) -> Pin<Box<dyn Future<Output = Result<bool, AuthError>> + Send + 'a>> {
        assert_eq!(
            identity.principal_link(),
            &crate::PrincipalLink::External {
                issuer: crate::google::GOOGLE_ISSUER.into(),
                subject: SUBJECT.into(),
            }
        );
        let answer = self.answer.lock().unwrap().clone();
        Box::pin(async move { answer })
    }
}

/// `user@example.com` signs in with Google; `admins` are the configured ones.
/// `durable` is what the product says about the person, `None` without a gate.
struct Fixture {
    state: AuthState,
    durable: Option<Arc<Durable>>,
}

impl Fixture {
    async fn new(admins: &[&str], durable: Option<bool>) -> Self {
        let base = test_auth_state_with_mock_google().await;
        base.store
            .add_allowed_user("user@example.com", "admin", "member", now_unix())
            .await
            .unwrap();
        Self::over(&base, admins, durable)
    }

    fn over(base: &AuthState, admins: &[&str], durable: Option<bool>) -> Self {
        let mut config = (*base.config).clone();
        config.admin_emails = admins.iter().map(ToString::to_string).collect();
        let state = AuthState::for_tests(
            config,
            base.store.clone(),
            (*base.signing_keys).clone(),
            base.google().clone(),
        );
        let durable = durable.map(|answer| {
            let gate = Arc::new(Durable {
                answer: Mutex::new(Ok(answer)),
                promotes: AtomicBool::new(false),
            });
            assert!(state.set_sign_in_gate(gate.clone()));
            gate
        });
        Self { state, durable }
    }

    async fn teammate() -> Self {
        Self::new(&["admin@example.com"], Some(false)).await
    }

    /// Finish an MCP client's sign-in; the query of its redirect.
    async fn sign_in(&self, scope: &str) -> HashMap<String, String> {
        let response = self
            .callback(scope, "http://127.0.0.1:7777/callback", None)
            .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap())
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    async fn callback(
        &self,
        scope: &str,
        redirect_uri: &str,
        native_poll_token_hash: Option<String>,
    ) -> axum::response::Response {
        self.state
            .store
            .insert_authorization_request(AuthorizationRequestRow {
                state: "admin-scope-state".into(),
                client_id: "client".into(),
                redirect_uri: redirect_uri.into(),
                client_state: "client-state".into(),
                native_poll_token_hash,
                resource: RESOURCE.into(),
                scope: scope.into(),
                provider_code_verifier: "provider-verifier".into(),
                code_challenge: challenge(),
                code_challenge_method: "S256".into(),
                created_at: now_unix(),
                expires_at: now_unix() + 300,
            })
            .await
            .unwrap();
        router(self.state.clone())
            .oneshot(
                Request::builder()
                    .uri("/auth/google/callback?state=admin-scope-state&code=upstream-code")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn post_token(&self, form: String) -> Result<TokenResponse, (StatusCode, String)> {
        let response = router(self.state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/token")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(form))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        if status == StatusCode::OK {
            Ok(serde_json::from_slice(&body).unwrap())
        } else {
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            Err((status, body["error"].as_str().unwrap().to_string()))
        }
    }

    async fn redeem(&self, code: &str) -> Result<TokenResponse, (StatusCode, String)> {
        self.post_token(format!(
            "grant_type=authorization_code&code={code}&client_id=client&redirect_uri=http://127.0.0.1:7777/callback&code_verifier=downstream-verifier"
        ))
        .await
    }

    async fn refresh(&self, token: &str) -> Result<TokenResponse, (StatusCode, String)> {
        self.post_token(format!(
            "grant_type=refresh_token&refresh_token={token}&client_id=client"
        ))
        .await
    }

    /// What an earlier release may have left: the Google credential and a
    /// refresh token for `scope`.
    async fn holding(&self, token: &str, scope: &str) {
        self.with_google_credential().await;
        self.state
            .store
            .upsert_refresh_token(RefreshTokenRow {
                refresh_token: token.into(),
                client_id: "client".into(),
                subject: SUBJECT.into(),
                resource: RESOURCE.into(),
                scope: scope.into(),
                provider_refresh_token: None,
                created_at: now_unix() - 60,
                expires_at: now_unix() + 3600,
            })
            .await
            .unwrap();
    }

    async fn with_google_credential(&self) {
        self.state
            .store
            .upsert_google_provider_credential(
                SUBJECT,
                Some("user@example.com"),
                "provider-refresh",
            )
            .await
            .unwrap();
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

fn challenge() -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(b"downstream-verifier"))
}

#[tokio::test]
async fn a_google_teammate_is_refused_admin_scope_and_gets_the_others() {
    for gate in [Some(false), None] {
        let teammate = Fixture::new(&["admin@example.com"], gate).await;
        // Any product's admin scope, wherever and however it stands in the list.
        for scope in [
            "lab:admin",
            ADMIN_SCOPES,
            " lab:admin\tlab ",
            "syslog:read syslog:admin",
        ] {
            let answer = teammate.sign_in(scope).await;
            assert_eq!(answer.get("error").unwrap(), "access_denied", "{scope}");
            assert!(!answer.contains_key("code"), "{scope}");
            assert_eq!(answer["state"], "client-state");
        }
        let code = teammate.sign_in("lab:read lab").await["code"].clone();
        assert_eq!(teammate.redeem(&code).await.unwrap().scope, "lab:read lab");
    }
}

#[tokio::test]
async fn configured_and_durable_administrators_keep_admin_scope() {
    for (admins, durable) in [
        (&["user@example.com"][..], None),
        (&["Other@example.com", "User@Example.com"][..], Some(false)),
        (&["admin@example.com"][..], Some(true)),
    ] {
        let admin = Fixture::new(admins, durable).await;
        let code = admin.sign_in(ADMIN_SCOPES).await["code"].clone();
        let first = admin.redeem(&code).await.unwrap();
        assert_eq!(first.scope, ADMIN_SCOPES, "{admins:?}");
        let second = admin.refresh(&first.refresh_token.unwrap()).await.unwrap();
        assert_eq!(second.scope, ADMIN_SCOPES, "{admins:?}");
    }
}

/// Signing in can give a person the account they had at another login, so the
/// question about the account comes after it.
#[tokio::test]
async fn an_account_received_at_sign_in_counts_for_it() {
    let person = Fixture::teammate().await;
    let gate = person.durable.as_ref().unwrap();
    gate.promotes.store(true, Ordering::Relaxed);
    assert!(person.sign_in(ADMIN_SCOPES).await.contains_key("code"));
}

/// An app that waits for its code instead of receiving a redirect.
#[tokio::test]
async fn a_polling_app_gets_no_code_for_a_refused_scope() {
    let teammate = Fixture::teammate().await;
    let native = crate::metadata::native_callback_endpoint(&teammate.state);
    for (scope, status) in [
        (ADMIN_SCOPES, StatusCode::ACCEPTED),
        ("lab", StatusCode::OK),
    ] {
        let poll_token = format!("poll-{scope}");
        let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(poll_token.as_bytes()));
        teammate.callback(scope, &native, Some(hash)).await;
        let body = serde_json::json!({ "poll_token": poll_token }).to_string();
        let poll = router(teammate.state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/native/poll")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(poll.status(), status, "{scope}");
    }
}

/// The operator's own address must work when the access store does not.
#[tokio::test]
async fn an_unreadable_store_stops_only_durable_administrators_for_now() {
    let cannot_tell = || Err(AuthError::Server("the store cannot tell".into()));
    let durable = Fixture::new(&["admin@example.com"], Some(true)).await;
    durable.holding("durable-refresh", ADMIN_SCOPES).await;
    let gate = durable.durable.as_ref().unwrap();
    gate.answers(cannot_tell());
    assert_eq!(durable.sign_in(ADMIN_SCOPES).await["error"], "server_error");
    let (status, _) = durable.refresh("durable-refresh").await.unwrap_err();
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(durable.holds("durable-refresh").await);
    gate.answers(Ok(true));
    durable.refresh("durable-refresh").await.unwrap();

    let configured = Fixture::new(&["user@example.com"], Some(false)).await;
    configured.durable.as_ref().unwrap().answers(cannot_tell());
    assert!(configured.sign_in(ADMIN_SCOPES).await.contains_key("code"));
}

/// A refresh token from before the rule, or from before somebody stopped being
/// an administrator, ends at its next use. Their other tokens and the Google
/// credential behind them stay.
#[tokio::test]
async fn an_admin_refresh_token_ends_with_the_administrator_role() {
    let teammate = Fixture::teammate().await;
    teammate.holding("admin-refresh", ADMIN_SCOPES).await;
    teammate.holding("member-refresh", "lab:read lab").await;
    let refused = teammate.refresh("admin-refresh").await.unwrap_err();
    assert_eq!(
        refused,
        (StatusCode::UNAUTHORIZED, "oauth_needs_reauth".to_string())
    );
    assert!(!teammate.holds("admin-refresh").await);
    assert!(
        teammate
            .state
            .store
            .has_google_provider_credential_for_subject(SUBJECT)
            .await
            .unwrap()
    );
    let kept = teammate.refresh("member-refresh").await.unwrap();
    assert_eq!(kept.scope, "lab:read lab");
}

/// What stays open for a client asks whether its grant would still be renewed.
#[tokio::test]
async fn an_admin_grant_stops_being_renewable_with_the_role() {
    let person = Fixture::new(&["admin@example.com"], Some(true)).await;
    let state = Arc::new(person.state.clone());
    let mut grants = Vec::new();
    for scope in [ADMIN_SCOPES, "lab"] {
        let code = person.sign_in(scope).await["code"].clone();
        let token = person.redeem(&code).await.unwrap().access_token;
        let claims =
            jsonwebtoken::dangerous::insecure_decode::<crate::jwt::AccessClaims>(&token).unwrap();
        grants.push(
            crate::auth_context::VerifiedOAuthGrant::from_claims(&state, &claims.claims).unwrap(),
        );
    }
    let [admin, member] = &grants[..] else {
        unreachable!()
    };
    assert!(admin.renewable_email().await.unwrap().is_some());
    let gate = person.durable.as_ref().unwrap();
    gate.answers(Err(AuthError::Server("the store cannot tell".into())));
    assert!(admin.renewable_email().await.is_err());
    gate.answers(Ok(false));
    assert!(admin.renewable_email().await.unwrap().is_none());
    assert!(member.renewable_email().await.unwrap().is_some());
}

/// Repeating a refresh inside its grace window returns the stored answer, so it
/// asks the same question.
#[tokio::test]
async fn a_repeated_refresh_is_refused_once_the_role_is_gone() {
    let admin = Fixture::new(&["user@example.com"], None).await;
    admin.holding("first-refresh", ADMIN_SCOPES).await;
    let successor = admin
        .refresh("first-refresh")
        .await
        .unwrap()
        .refresh_token
        .unwrap();
    admin.holding("member-refresh", "lab").await;
    let demoted = Fixture::over(&admin.state, &["admin@example.com"], Some(false));
    assert_eq!(
        demoted.refresh("first-refresh").await.unwrap_err(),
        (StatusCode::BAD_REQUEST, "invalid_grant".to_string())
    );
    assert!(!demoted.holds(&successor).await);
    demoted.refresh("member-refresh").await.unwrap();
}

#[tokio::test]
async fn a_code_is_redeemed_under_the_policy_of_that_moment() {
    let teammate = Fixture::teammate().await;
    teammate.with_google_credential().await;
    for (code, scope, redeemed) in [
        ("admin-code", ADMIN_SCOPES, false),
        ("member-code", "lab", true),
    ] {
        teammate
            .state
            .store
            .insert_auth_code(AuthorizationCodeRow {
                code: code.into(),
                client_id: "client".into(),
                subject: SUBJECT.into(),
                redirect_uri: "http://127.0.0.1:7777/callback".into(),
                resource: RESOURCE.into(),
                scope: scope.into(),
                code_challenge: challenge(),
                code_challenge_method: "S256".into(),
                provider_refresh_token: None,
                created_at: now_unix(),
                expires_at: now_unix() + 300,
            })
            .await
            .unwrap();
        assert_eq!(teammate.redeem(code).await.is_ok(), redeemed, "{code}");
    }
}
