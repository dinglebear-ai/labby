//! Finishing a personal sign-in in a browser whose Labby session lives on
//! another address than the gateway's.

use std::sync::Arc;

use axum::{
    Router,
    body::{self, Body},
    http::{HeaderMap, Request, StatusCode, header},
    response::Response,
};
use labby_auth::upstream::encryption::load_key;
use labby_runtime::gateway_config::UpstreamConfig;
use tower::ServiceExt;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

use super::browser_routes;
use super::tests::{callback_test_state, now_seconds, test_auth_state_at};
use crate::api::state::AppState;
use crate::dispatch::gateway::config_store::test_gateway_manager;
use crate::dispatch::gateway::manager::GatewayRuntimeHandle;

#[path = "sign_in_tests.rs"]
mod sign_in_links;

const GATEWAY: &str = "lab.example.com";
const WEB: &str = "web.example.com";

/// One personal sign-in to `personal`, started by ana.
struct SignIn {
    app: Router,
    state: AppState,
    csrf: String,
    oauth: labby_auth::upstream::manager::UpstreamOauthManager,
    store: labby_auth::sqlite::SqliteStore,
    cookie_name: String,
    _held: (tempfile::TempDir, tempfile::TempDir, MockServer),
}

impl SignIn {
    /// `login_callback` is the address the identity provider sends browsers to.
    async fn start(login_callback: Option<&str>) -> Self {
        let (dir, store, _) = callback_test_state().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": format!("{}/mcp", server.uri()),
                "authorization_endpoint": format!("{}/authorize", server.uri()),
                "token_endpoint": format!("{}/token", server.uri()),
                "code_challenge_methods_supported": ["S256"]
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "fixture", "token_type": "Bearer", "expires_in": 3600
            })))
            .mount(&server)
            .await;
        let config: UpstreamConfig = serde_json::from_value(serde_json::json!({
            "name": "personal", "enabled": true, "url": format!("{}/mcp", server.uri()),
            "oauth": {
                "mode": "authorization_code_pkce",
                "registration": {"strategy": "preregistered", "client_id": "fixture"}
            }
        }))
        .unwrap();
        let callback = format!("https://{GATEWAY}/auth/upstream/callback");
        let key = load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap();
        let oauth = labby_auth::upstream::manager::UpstreamOauthManager::new(
            store.clone(),
            key.clone(),
            config.clone(),
            callback.clone(),
        );
        let managers = Arc::new(dashmap::DashMap::new());
        managers.insert("personal".into(), oauth.clone());
        let manager = Arc::new(
            test_gateway_manager(
                dir.path().join("personal.toml"),
                GatewayRuntimeHandle::default(),
            )
            .with_oauth_resources(store.clone(), key, callback)
            .with_upstream_oauth_managers(managers)
            .with_sign_in_page(
                format!("https://{WEB}/auth/upstream/sign-in/")
                    .parse()
                    .unwrap(),
            ),
        );
        manager.replace_config_for_tests(vec![config]).await;
        let started = crate::dispatch::gateway::dispatch_with_manager_scoped(
            &manager,
            "gateway.oauth.authorize",
            serde_json::json!({"upstream": "personal"}),
            crate::dispatch::gateway::GatewayEnrichmentScope {
                oauth_subject: Some("ana".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let csrf = url::Url::parse(started["authorization_url"].as_str().unwrap())
            .unwrap()
            .query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1
            .into_owned();
        let (auth_dir, auth_state) = test_auth_state_at(login_callback).await;
        for person in ["ana", "ben"] {
            let email = format!("{person}@example.com");
            let binding = auth_state.inbound_provider_binding();
            auth_state
                .store
                .upsert_bound_browser_session(
                    labby_auth::types::BrowserSessionRow {
                        session_id: format!("{person}-session"),
                        subject: person.into(),
                        email: Some(email.clone()),
                        csrf_token: "browser-csrf".into(),
                        created_at: now_seconds(),
                        expires_at: now_seconds() + 3600,
                        project_binding: None,
                    },
                    binding.clone(),
                )
                .await
                .unwrap();
            auth_state
                .store
                .upsert_bound_verified_inbound_identity(person, &email, now_seconds(), binding)
                .await
                .unwrap();
        }
        let cookie_name = auth_state.config.session_cookie_name.clone();
        let state = AppState::new()
            .with_auth_config((*auth_state.config).clone())
            .with_oauth_state(auth_state)
            .with_gateway_manager(manager);
        Self {
            app: browser_routes(state.clone())
                .router
                .with_state(state.clone()),
            state,
            csrf,
            oauth,
            store,
            cookie_name,
            _held: (dir, auth_dir, server),
        }
    }

    fn arrival(&self) -> String {
        format!(
            "https://{GATEWAY}/auth/upstream/callback?code=fixture-code&state={}",
            self.csrf
        )
    }

    /// Opens an absolute address in a browser signed in as `person`.
    async fn open(&self, address: &str, person: Option<&str>) -> Response {
        let address = url::Url::parse(address).unwrap();
        let mut request = Request::builder()
            .uri(format!(
                "{}?{}",
                address.path(),
                address.query().unwrap_or_default()
            ))
            .header(header::HOST, address.host_str().unwrap());
        if let Some(person) = person {
            request = request.header(
                header::COOKIE,
                format!("{}={person}-session", self.cookie_name),
            );
        }
        self.app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn pending(&self) -> bool {
        self.store
            .find_upstream_oauth_state_owner(&self.csrf, now_seconds())
            .await
            .unwrap()
            .is_some()
    }
}

fn location(response: &Response) -> url::Url {
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap()
}

fn holds_no_trace(headers: &HeaderMap) {
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
}

/// The page the login comes back to, as an absolute address.
fn after_login(login: &url::Url) -> String {
    let (_, back) = login
        .query_pairs()
        .find(|(key, _)| key == "return_to")
        .unwrap();
    assert!(back.starts_with("/auth/upstream/callback?"), "{back}");
    login.join(&back).unwrap().to_string()
}

async fn page(response: Response) -> String {
    let kind = response.headers()[header::CONTENT_TYPE].to_str().unwrap();
    assert!(kind.starts_with("text/html"), "{kind}");
    let bytes = body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The gateway's address has no session cookie, so the browser is handed to
/// the address that does and finishes there with the same request.
#[tokio::test]
async fn a_sign_in_finishes_on_the_address_that_holds_the_session() {
    let sign_in = SignIn::start(Some("https://web.example.com/auth/google/callback")).await;

    let moved = sign_in.open(&sign_in.arrival(), None).await;
    holds_no_trace(moved.headers());
    let there = location(&moved);
    assert_eq!(there.host_str(), Some(WEB));
    assert_eq!(there.path(), "/auth/upstream/callback");
    assert!(sign_in.pending().await);

    let done = location(&sign_in.open(there.as_str(), Some("ana")).await);
    assert!(done.query().unwrap().contains("status=ok"), "{done}");
    assert!(sign_in.oauth.has_credentials("ana").await.unwrap());
}

/// Nobody is signed in there either: log in once, come back, finish.
#[tokio::test]
async fn a_signed_out_browser_logs_in_first_and_carries_on() {
    let sign_in = SignIn::start(Some("https://web.example.com/auth/google/callback")).await;
    let there = location(&sign_in.open(&sign_in.arrival(), None).await);

    let sent = sign_in.open(there.as_str(), None).await;
    holds_no_trace(sent.headers());
    let login = location(&sent);
    assert_eq!(login.host_str(), Some(WEB));
    assert_eq!(login.path(), "/auth/login");
    let back = after_login(&login);

    // A browser that keeps no cookie gets an explanation, not another round.
    let stuck = sign_in.open(&back, None).await;
    assert_eq!(stuck.status(), StatusCode::UNAUTHORIZED);
    assert!(page(stuck).await.contains("ana@example.com"));
    assert!(sign_in.pending().await);

    let done = location(&sign_in.open(&back, Some("ana")).await);
    assert!(done.query().unwrap().contains("status=ok"), "{done}");
    assert!(sign_in.oauth.has_credentials("ana").await.unwrap());
}

/// With one address there is nowhere to hand over to.
#[tokio::test]
async fn one_address_goes_straight_to_the_login() {
    let sign_in = SignIn::start(None).await;
    let login = location(&sign_in.open(&sign_in.arrival(), None).await);
    assert_eq!(login.host_str(), Some(GATEWAY));
    assert_eq!(login.path(), "/auth/login");
    let done = location(&sign_in.open(&after_login(&login), Some("ana")).await);
    assert!(done.query().unwrap().contains("status=ok"), "{done}");
}

/// Someone else's browser never finishes it, wherever it is opened, and is
/// told which account it needs.
#[tokio::test]
async fn another_account_is_told_whose_sign_in_it_is() {
    let sign_in = SignIn::start(Some("https://web.example.com/auth/google/callback")).await;
    let there = location(&sign_in.open(&sign_in.arrival(), Some("ben")).await);
    assert_eq!(there.host_str(), Some(WEB));

    let refused = sign_in.open(there.as_str(), Some("ben")).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let html = page(refused).await;
    assert!(html.contains("ana@example.com"), "{html}");
    assert!(html.contains("ben@example.com"), "{html}");
    assert!(sign_in.pending().await);
    for person in ["ana", "ben", "gateway"] {
        assert!(!sign_in.oauth.has_credentials(person).await.unwrap());
    }

    // The right account can still finish it.
    let done = location(&sign_in.open(there.as_str(), Some("ana")).await);
    assert!(done.query().unwrap().contains("status=ok"), "{done}");
}

/// A link that ran out says so on a page.
#[tokio::test]
async fn an_expired_sign_in_shows_a_page() {
    let sign_in = SignIn::start(None).await;
    let gone = sign_in
        .open(
            "https://lab.example.com/auth/upstream/callback?code=c&state=gone",
            Some("ana"),
        )
        .await;
    assert_eq!(gone.status(), StatusCode::UNAUTHORIZED);
    assert!(page(gone).await.contains("Start it again"));
}
