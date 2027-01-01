//! The page behind a sign-in link, in the whole router.

use labby_gateway::gateway::sign_in::{SignInRights, SignInState};

use super::*;
use crate::api::router::build_router;
use crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;

const LOGIN: Option<&str> = Some("https://web.example.com/auth/google/callback");

impl SignIn {
    /// The same Labby with its real router, in which the login is checked.
    async fn with_router(mut self) -> Self {
        let auth = self.state.oauth_state.as_deref().cloned();
        for person in ["ana@example.com", "ben@example.com"] {
            let store = &auth.as_ref().unwrap().store;
            store
                .add_allowed_user(person, "test", "member", now_seconds())
                .await
                .unwrap();
        }
        self.app = build_router(self.state.clone(), None, auth, None, &[]);
        self
    }

    async fn link(&self, subject: &str) -> (String, String) {
        let manager = self.state.gateway_manager.as_ref().unwrap();
        let help = manager
            .sign_in_help("personal", subject, SignInRights::Write)
            .await;
        let link = help.link().unwrap();
        (link.url.clone(), link.id.clone())
    }

    fn link_state(&self, id: &str) -> SignInState {
        let manager = self.state.gateway_manager.as_ref().unwrap();
        manager.sign_in_target(id).unwrap().state
    }

    async fn open_page(&self, url: &str, person: Option<&str>) -> Response {
        let mut request = Request::builder()
            .uri(url::Url::parse(url).unwrap().path())
            .header(header::HOST, WEB)
            .header(header::ACCEPT, "text/html");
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
}

#[tokio::test]
async fn a_link_leads_to_the_server_and_tells_who_waits() {
    let sign_in = SignIn::start(LOGIN).await.with_router().await;
    let (url, id) = sign_in.link("ana").await;
    let sent = sign_in.open_page(&url, Some("ana")).await;
    holds_no_trace(sent.headers());
    let there = location(&sent);
    assert_eq!(there.path(), "/authorize");
    assert_eq!(sign_in.link_state(&id), SignInState::Waiting);

    let (_, state) = there.query_pairs().find(|(key, _)| key == "state").unwrap();
    let back = format!("https://{WEB}/auth/upstream/callback?code=c&state={state}");
    location(&sign_in.open(&back, Some("ana")).await);
    assert_eq!(sign_in.link_state(&id), SignInState::Done);
    let again = sign_in.open_page(&url, Some("ana")).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert!(page(again).await.contains("Already Signed In"));
}

#[tokio::test]
async fn refusing_at_the_server_ends_the_wait() {
    let sign_in = SignIn::start(LOGIN).await.with_router().await;
    let (url, id) = sign_in.link("ana").await;
    let there = location(&sign_in.open_page(&url, Some("ana")).await);
    let (_, state) = there.query_pairs().find(|(key, _)| key == "state").unwrap();
    let back = format!("https://{WEB}/auth/upstream/callback?error=access_denied&state={state}");
    location(&sign_in.open(&back, Some("ana")).await);
    assert_eq!(sign_in.link_state(&id), SignInState::Declined);
}

#[tokio::test]
async fn a_link_signs_in_nobody_else() {
    let sign_in = SignIn::start(LOGIN).await.with_router().await;
    let (url, _) = sign_in.link("ana").await;
    let refused = sign_in.open_page(&url, Some("ben")).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let html = page(refused).await;
    assert!(
        html.contains("ana@example.com") && html.contains("ben@example.com"),
        "{html}"
    );

    // The gateway's own credential takes an administrator.
    let (url, _) = sign_in.link(SHARED_GATEWAY_OAUTH_SUBJECT).await;
    let refused = sign_in.open_page(&url, Some("ben")).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert!(page(refused).await.contains("administrator"));

    let gone = sign_in
        .open_page(
            &format!("https://{WEB}/auth/upstream/sign-in/guess"),
            Some("ana"),
        )
        .await;
    assert!(page(gone).await.contains("Start it again"));
}

#[tokio::test]
async fn a_signed_out_browser_logs_in_and_comes_back() {
    let sign_in = SignIn::start(LOGIN).await.with_router().await;
    let (url, _) = sign_in.link("ana").await;
    let sent = sign_in.open_page(&url, None).await;
    assert_eq!(sent.status(), StatusCode::SEE_OTHER);
    let login = sent.headers()[header::LOCATION].to_str().unwrap();
    let path = url::Url::parse(&url).unwrap().path().to_owned();
    assert!(login.starts_with("/auth/login?return_to="), "{login}");
    let login = url::Url::parse(&format!("https://{WEB}{login}")).unwrap();
    assert!(login.query_pairs().any(|(_, back)| back == path), "{login}");
}

/// A Labby whose web app is opened with its token has no login page to go to.
#[tokio::test]
async fn a_token_login_gets_a_page_and_then_goes_on() {
    let mut sign_in = SignIn::start(None).await;
    sign_in.state.oauth_state = None;
    sign_in.app = build_router(sign_in.state.clone(), Some("token".into()), None, None, &[]);
    let (url, id) = sign_in.link(SHARED_GATEWAY_OAUTH_SUBJECT).await;
    let first = sign_in.open_page(&url, None).await;
    assert_eq!(first.status(), StatusCode::UNAUTHORIZED);
    let html = page(first).await;
    assert!(
        html.contains("Sign In to Labby First") && html.contains(&id),
        "{html}"
    );
}
