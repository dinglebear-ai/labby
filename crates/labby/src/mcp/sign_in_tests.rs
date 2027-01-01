use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::FutureExt as _;
use rmcp::model::{CallToolResult, ContentBlock, InputRequest, RequestMetaObject};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

use super::*;
use crate::dispatch::gateway::config_store::test_gateway_manager;
use crate::dispatch::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
use crate::mcp::tasks_test_support::{context, server_fixture};

const PAGE: &str = "https://lab.example.com/auth/upstream/sign-in/";

struct Fixture {
    server: LabMcpServer,
    manager: Arc<GatewayManager>,
    owner: labby_auth::VerifiedIdentity,
    peer: rmcp::service::Peer<RoleServer>,
    /// How often the call was tried, and how often that needs a sign-in.
    tried: Arc<AtomicUsize>,
    refusals: usize,
    _held: Box<Mutex<dyn std::any::Any + Send>>,
}

impl Fixture {
    async fn new(refusals: usize) -> Self {
        let (directory, mut server, store, owner) = server_fixture().await;
        let web = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": format!("{}/mcp", web.uri()),
                "authorization_endpoint": format!("{}/authorize", web.uri()),
                "token_endpoint": format!("{}/token", web.uri()),
                "code_challenge_methods_supported": ["S256"]
            })))
            .mount(&web)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "fixture", "token_type": "Bearer", "expires_in": 3600
            })))
            .mount(&web)
            .await;
        let config: crate::config::UpstreamConfig = serde_json::from_value(json!({
            "name": "notes", "enabled": true, "url": format!("{}/mcp", web.uri()),
            "oauth": {
                "mode": "authorization_code_pkce",
                "registration": {"strategy": "preregistered", "client_id": "fixture"}
            }
        }))
        .unwrap();
        let sqlite = labby_auth::sqlite::SqliteStore::open(directory.path().join("oauth.db"))
            .await
            .unwrap();
        let key = labby_auth::upstream::encryption::load_key(
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        )
        .unwrap();
        let callback = "https://lab.example.com/auth/upstream/callback".to_owned();
        let managers = Arc::new(dashmap::DashMap::new());
        managers.insert(
            "notes".to_owned(),
            labby_auth::upstream::manager::UpstreamOauthManager::new(
                sqlite.clone(),
                key.clone(),
                config.clone(),
                callback.clone(),
            ),
        );
        let cache = labby_auth::upstream::cache::OauthClientCache::new(Arc::clone(&managers));
        let runtime = GatewayRuntimeHandle::default();
        let pool = labby_gateway::upstream::pool::UpstreamPool::new();
        runtime
            .swap(Some(Arc::new(pool.with_oauth_client_cache(cache.clone()))))
            .await;
        let manager = Arc::new(
            test_gateway_manager(directory.path().join("labby.toml"), runtime)
                .with_oauth_client_cache(cache)
                .with_oauth_resources(sqlite, key, callback)
                .with_upstream_oauth_managers(managers)
                .with_sign_in_page(PAGE.parse().unwrap()),
        );
        manager.replace_config_for_tests(vec![config]).await;
        server.gateway_manager = Some(Arc::clone(&manager));
        let (transport, client) = tokio::io::duplex(4096);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server.clone(),
            transport,
            None,
        );
        Self {
            server,
            manager,
            owner,
            peer: running.peer().clone(),
            tried: Arc::default(),
            refusals,
            _held: Box::new(Mutex::new((directory, store, web, running, client))),
        }
    }

    fn context(&self) -> RequestContext<RoleServer> {
        context(self.peer.clone(), &self.owner, false)
    }

    async fn call(&self, request: CallToolRequestParams) -> CallToolResponse {
        self.call_as(request, &self.context()).await
    }

    async fn call_as(
        &self,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> CallToolResponse {
        self.try_call_as(request, context).await.unwrap()
    }

    async fn try_call_as(
        &self,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let (tried, refusals) = (Arc::clone(&self.tried), self.refusals);
        self.server
            .call_with_sign_in(
                "add_note",
                "call_tool",
                request,
                Instant::now(),
                context,
                move |request, _| {
                    let tried = Arc::clone(&tried);
                    async move {
                        if tried.fetch_add(1, Ordering::SeqCst) < refusals {
                            let needed = SignInNeeded {
                                upstream: "notes".into(),
                                subject: "ana".into(),
                            };
                            return (Ok(CallToolResult::error(vec![]).into()), Some(needed));
                        }
                        let state = request.request_state.unwrap_or_default();
                        let result = CallToolResult::success(vec![ContentBlock::text(state)]);
                        (Ok(result.into()), None)
                    }
                    .boxed()
                },
            )
            .await
    }

    /// What ana does in the browser.
    async fn sign_in(&self) {
        let begun = self
            .manager
            .begin_upstream_authorization("notes", "ana")
            .await
            .unwrap();
        let state = url::Url::parse(&begun.authorization_url)
            .unwrap()
            .query_pairs()
            .find(|(key, _)| key == "state")
            .unwrap()
            .1
            .into_owned();
        self.manager
            .complete_upstream_authorization_callback("notes", "ana", "code", &state)
            .await
            .unwrap();
    }
}

fn request(elicitation: Value) -> CallToolRequestParams {
    let mut request = CallToolRequestParams::new("add_note")
        .with_arguments(serde_json::from_value(json!({"text": "milk"})).unwrap());
    let mut meta = RequestMetaObject::new();
    meta.set_client_capabilities(
        serde_json::from_value(json!({ "elicitation": elicitation })).unwrap(),
    );
    request.meta = Some(meta);
    // The upstream had asked something itself before its sign-in lapsed.
    request.request_state = Some("upstream-state".into());
    request
}

fn retry(asked: &InputRequiredResult, action: Option<&str>) -> CallToolRequestParams {
    let mut request = request(json!({"url": {}}));
    request.request_state = asked.request_state.clone();
    request.input_responses =
        action.map(|action| [(INPUT_KEY.to_owned(), json!({ "action": action }))].into());
    request
}

fn asked(response: CallToolResponse) -> InputRequiredResult {
    let CallToolResponse::InputRequired(asked) = response else {
        panic!("not asked: {response:?}")
    };
    asked
}

fn answer(response: CallToolResponse) -> (bool, String) {
    let CallToolResponse::Complete(result) = response else {
        panic!("not finished: {response:?}")
    };
    let text = serde_json::to_value(&result.content).unwrap()[0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    (result.is_error == Some(true), text)
}

#[tokio::test]
async fn the_same_call_carries_on_after_the_sign_in() {
    let fixture = Fixture::new(1).await;
    let asked = asked(fixture.call(request(json!({"url": {}}))).await);
    let question =
        serde_json::to_value(&asked.input_requests.as_ref().unwrap()[INPUT_KEY]).unwrap();
    assert_eq!(question["params"]["mode"], "url");
    let url = question["params"]["url"].as_str().unwrap();
    assert!(url.starts_with(PAGE), "{url}");
    assert!(matches!(
        asked.input_requests.as_ref().unwrap()[INPUT_KEY],
        InputRequest::Elicitation(_)
    ));

    // The retry waits, and the sign-in lets it go on with the upstream's state.
    let (response, ()) = tokio::join!(
        fixture.call(retry(&asked, Some("accept"))),
        fixture.sign_in()
    );
    assert_eq!(answer(response), (false, "upstream-state".into()));
    assert_eq!(fixture.tried.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_long_sign_in_takes_several_rounds_and_then_gives_up() {
    let fixture = Fixture::new(usize::MAX).await;
    let mut round = asked(fixture.call(request(json!({"url": {}}))).await);
    tokio::time::pause();
    let mut action = Some("accept");
    for _ in 1..MAX_WAITS {
        round = asked(fixture.call(retry(&round, action)).await);
        assert!(round.input_requests.is_none(), "asked twice");
        action = None;
    }
    let (error, text) = answer(fixture.call(retry(&round, None)).await);
    assert!(error && text.contains(PAGE), "{text}");
    assert_eq!(fixture.tried.load(Ordering::SeqCst), 1);
}

/// Signing in at the end of the last wait still leaves the call a whole request.
#[tokio::test]
async fn a_sign_in_late_in_the_last_round_runs_in_the_next() {
    let fixture = Fixture::new(1).await;
    let mut round = asked(fixture.call(request(json!({"url": {}}))).await);
    tokio::time::pause();
    for _ in 1..MAX_WAITS {
        round = asked(fixture.call(retry(&round, Some("accept"))).await);
    }
    let late = async {
        tokio::time::sleep(LATE * 2).await;
        tokio::time::resume();
        fixture.sign_in().await;
    };
    let last = retry(&round, None);
    let (response, ()) = tokio::join!(fixture.call(last), late);
    round = asked(response);
    assert_eq!(fixture.tried.load(Ordering::SeqCst), 1);
    let response = fixture.call(retry(&round, None)).await;
    assert_eq!(answer(response), (false, "upstream-state".into()));
}

#[tokio::test]
async fn a_refusal_ends_the_call_without_running_it() {
    let fixture = Fixture::new(usize::MAX).await;
    let first = asked(fixture.call(request(json!({"url": {}}))).await);
    let (error, text) = answer(fixture.call(retry(&first, Some("decline"))).await);
    assert!(error && text.contains("declined"), "{text}");
    assert_eq!(fixture.tried.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_sign_in_that_does_not_help_is_not_asked_for_again() {
    let fixture = Fixture::new(usize::MAX).await;
    let first = asked(fixture.call(request(json!({"url": {}}))).await);
    fixture.sign_in().await;
    let (error, _) = answer(fixture.call(retry(&first, Some("accept"))).await);
    assert!(error);
    assert_eq!(fixture.tried.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_app_without_links_gets_them_in_words() {
    let fixture = Fixture::new(2).await;
    // Halfway through the upstream's own questions, part may have run.
    let (_, text) = answer(fixture.call(request(json!({"form": {}}))).await);
    assert!(
        text.contains("\"possible\"") && text.contains("may have run"),
        "{text}"
    );
    let mut fresh = request(json!({"form": {}}));
    fresh.request_state = None;
    let (error, text) = answer(fixture.call(fresh).await);
    assert!(error);
    let envelope: Value = serde_json::from_str(&text).unwrap();
    let error = &envelope["error"];
    assert_eq!(error["kind"], "oauth_needs_reauth");
    assert_eq!(error["side_effects"], "none_expected");
    assert_eq!(error["recovery"]["same_arguments"], "conditional");
    let url = error["sign_in_url"].as_str().unwrap();
    assert!(url.starts_with(PAGE) && error["message"].as_str().unwrap().contains(url));

    fixture.sign_in().await;
    assert!(!answer(fixture.call(request(json!({"form": {}}))).await).0);
}

/// Somebody else's state, or one for another call, is no more than unknown.
#[tokio::test]
async fn a_state_counts_only_for_its_own_call() {
    let fixture = Fixture::new(1).await;
    let mut fresh = request(json!({"url": {}}));
    fresh.request_state = None;
    let first = asked(fixture.call(fresh).await);
    let mut other = retry(&first, Some("accept"));
    other.arguments = Some(JsonObject::new());
    assert_eq!(answer(fixture.call(other).await), (false, String::new()));
    let mut stranger = fixture.context();
    stranger
        .extensions
        .get_mut::<axum::http::request::Parts>()
        .unwrap()
        .extensions
        .get_mut::<labby_auth::auth_context::AuthContext>()
        .unwrap()
        .sub = "ben".into();
    let theirs = fixture
        .call_as(retry(&first, Some("accept")), &stranger)
        .await;
    assert_eq!(answer(theirs), (false, String::new()));
    assert!(
        states()
            .held
            .contains_key(first.request_state.as_deref().unwrap())
    );
    // But a no never runs anything, known or not.
    let refused = fixture
        .try_call_as(retry(&first, Some("decline")), &stranger)
        .await;
    assert!(refused.unwrap_err().message.contains("not run"));
    assert_eq!(fixture.tried.load(Ordering::SeqCst), 3);
}

/// A call halfway through the upstream's questions does not start over when
/// Labby has lost its place in them.
#[tokio::test]
async fn a_forgotten_call_that_was_under_way_does_not_run_again() {
    let fixture = Fixture::new(1).await;
    let first = asked(fixture.call(request(json!({"url": {}}))).await);
    states()
        .held
        .remove(first.request_state.as_deref().unwrap())
        .unwrap();
    fixture.sign_in().await;
    let error = fixture
        .try_call_as(retry(&first, Some("accept")), &fixture.context())
        .await
        .unwrap_err();
    assert!(error.message.contains("may have run"), "{error}");
    assert_eq!(error.data.unwrap()["side_effects"], "possible");
    assert_eq!(fixture.tried.load(Ordering::SeqCst), 1);
}

/// A client or proxy may send the retry again. The call runs once.
#[tokio::test]
async fn a_state_lets_one_request_go_on() {
    let fixture = Fixture::new(1).await;
    let first = asked(fixture.call(request(json!({"url": {}}))).await);
    let again = || retry(&first, Some("accept"));
    let context = fixture.context();
    // A client that hung up can come back.
    drop(tokio::time::timeout(Duration::from_millis(20), fixture.call(again())).await);
    let (ran, copy, ()) = tokio::join!(
        fixture.call(again()),
        fixture.try_call_as(again(), &context),
        fixture.sign_in()
    );
    assert!(!answer(ran).0);
    assert!(copy.unwrap_err().message.contains("not run"));
    assert!(fixture.try_call_as(again(), &context).await.is_err());
    assert_eq!(fixture.tried.load(Ordering::SeqCst), 2);
}

/// Pressing Deny ends every call that waits, and each names the right account.
#[tokio::test]
async fn a_refusal_on_the_servers_page_reaches_all_calls() {
    let fixture = Fixture::new(usize::MAX).await;
    let first = asked(fixture.call(request(json!({"url": {}}))).await);
    let second = asked(fixture.call(request(json!({"url": {}}))).await);
    fixture.manager.sign_in_declined("notes", "ana");
    for asked in [first, second] {
        let (error, text) = answer(fixture.call(retry(&asked, Some("accept"))).await);
        assert!(error && text.contains("same account"), "{text}");
        let envelope: Value = serde_json::from_str(&text).unwrap();
        let url = envelope["error"]["sign_in_url"].as_str().unwrap();
        let target = fixture.manager.sign_in_target(&url[PAGE.len()..]).unwrap();
        assert_eq!(target.subject, "ana");
    }
}

/// The server's refusal of the old credential arrives after the new sign-in.
#[tokio::test]
async fn a_late_refusal_is_repeated_without_a_question() {
    let fixture = Fixture::new(0).await;
    let tried = AtomicUsize::new(0);
    let context = fixture.context();
    let response = fixture
        .server
        .call_with_sign_in(
            "add_note",
            "call_tool",
            request(json!({"url": {}})),
            Instant::now(),
            &context,
            |request, _| {
                let first = tried.fetch_add(1, Ordering::SeqCst) == 0;
                let fixture = &fixture;
                async move {
                    if first {
                        fixture.sign_in().await;
                        let needed = SignInNeeded {
                            upstream: "notes".into(),
                            subject: "ana".into(),
                        };
                        return (Ok(CallToolResult::error(vec![]).into()), Some(needed));
                    }
                    let text = ContentBlock::text(request.request_state.unwrap());
                    (Ok(CallToolResult::success(vec![text]).into()), None)
                }
                .boxed()
            },
        )
        .await
        .unwrap();
    assert_eq!(answer(response), (false, "upstream-state".into()));
}

/// The client calls through one Labby to another, whose server needs a sign-in.
#[tokio::test]
async fn a_labby_behind_this_one_gets_its_own_state_back() {
    let front = Fixture::new(0).await;
    let behind = Fixture::new(1).await;
    let (front_context, behind_context) = (front.context(), behind.context());
    let through = async |request| {
        front
            .server
            .call_with_sign_in(
                "add_note",
                "call_tool",
                request,
                Instant::now(),
                &front_context,
                |request, _| {
                    let (behind, context) = (&behind, &behind_context);
                    async move { (behind.try_call_as(request, context).await, None) }.boxed()
                },
            )
            .await
            .unwrap()
    };
    let asked = asked(through(request(json!({"url": {}}))).await);
    let (response, ()) = tokio::join!(through(retry(&asked, Some("accept"))), behind.sign_in());
    assert_eq!(answer(response), (false, "upstream-state".into()));
    assert_eq!(behind.tried.load(Ordering::SeqCst), 2);
}

/// With Code Mode on, a linked Labby or a widget still reaches a hidden tool.
/// Looking that tool up can already fail for want of a sign-in.
#[tokio::test]
async fn a_marked_call_to_a_hidden_tool_asks_too() {
    let fixture = Fixture::new(0).await;
    let mut call = request(json!({"url": {}}));
    call.request_state = None;
    labby_gateway::upstream::pool::linked_wire::mark(&mut call.meta, 1, false);
    let (meta, context) = (call.meta.clone(), fixture.context());
    let attempt = |call: CallToolRequestParams| {
        fixture.server.boxed_call_tool_upstream_impl(
            "notes::add_note",
            "",
            call,
            crate::mcp::call_tool_upstream::UpstreamTarget::BehindCodeMode,
            Instant::now(),
            "ana",
            None,
            &context,
        )
    };
    let first = asked(attempt(call.clone()).await.unwrap());
    assert!(
        first
            .input_requests
            .as_ref()
            .unwrap()
            .contains_key(INPUT_KEY)
    );
    let mut no = retry(&first, Some("decline"));
    no.meta = meta;
    let (error, text) = answer(attempt(no).await.unwrap());
    assert!(
        error && text.contains("declined") && text.contains(PAGE),
        "{text}"
    );

    // In words for an app that cannot show links.
    let mut words = call;
    words
        .meta
        .as_mut()
        .unwrap()
        .set_client_capabilities(Default::default());
    let (error, text) = answer(attempt(words).await.unwrap());
    assert!(error && text.contains("sign_in_url"), "{text}");
}
