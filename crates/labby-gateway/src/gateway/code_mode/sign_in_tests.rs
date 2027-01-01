//! A script's call to a server whose sign-in lapsed, over real HTTP.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use labby_codemode::{
    CodeModeCaller, CodeModeCallerCapabilities, CodeModeHost, CodeModeInputBroker,
    CodeModeInputError, CodeModeInputResponses, CodeModeSurface, RunClock, ToolScope,
};
use serde_json::{Value, json};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::*;
use crate::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;
use crate::gateway::runtime::GatewayRuntimeHandle;
use crate::upstream::pool::UpstreamPool;

const SERVER: &str = "notes";
const PAGE: &str = "https://lab.example.com/auth/upstream/sign-in/";

/// An MCP server with OAuth. Only the newest access token works.
#[derive(Clone, Default)]
struct Upstream {
    newest: Arc<AtomicUsize>,
    /// Tokens it hands out, but never accepts.
    refuses_all: Arc<AtomicUsize>,
    runs: Arc<AtomicUsize>,
    /// Asks a question first, and forgets the sign-in before the answer.
    lapses_midway: Arc<AtomicBool>,
}

impl Upstream {
    fn expire(&self) {
        self.newest.fetch_add(1, Ordering::SeqCst);
    }
    fn runs(&self) -> usize {
        self.runs.load(Ordering::SeqCst)
    }
}

impl Respond for Upstream {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let base = format!("http://{}", request.headers["host"].to_str().unwrap());
        let path = request.url.path();
        if path == "/token" {
            let token = self.newest.fetch_add(1, Ordering::SeqCst) + 1;
            return ResponseTemplate::new(200).set_body_json(json!({
                "access_token": format!("token-{token}"),
                "token_type": "Bearer", "expires_in": 3600
            }));
        }
        if path != "/mcp" {
            return ResponseTemplate::new(200).set_body_json(json!({
                "issuer": format!("{base}/mcp"), "resource": format!("{base}/mcp"),
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "code_challenge_methods_supported": ["S256"]
            }));
        }
        let newest = format!("Bearer token-{}", self.newest.load(Ordering::SeqCst));
        let accepted = request
            .headers
            .get("authorization")
            .is_some_and(|token| token.to_str().unwrap() == newest);
        if !accepted || self.refuses_all.load(Ordering::SeqCst) > 0 {
            return ResponseTemplate::new(401)
                .insert_header("www-authenticate", "Bearer error=\"invalid_token\"");
        }
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let result = match body["method"].as_str().unwrap_or_default() {
            "server/discover" => json!({
                "resultType": "complete", "supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER, "version": "1.0.0"},
                "ttlMs": 0, "cacheScope": "private"
            }),
            "tools/list" => json!({"tools": [{
                "name": "add_note", "description": "Add a note",
                "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}
            }]}),
            "tools/call" if self.lapses_midway.load(Ordering::SeqCst) => {
                self.expire();
                json!({
                    "resultType": "input_required", "requestState": "half-way",
                    "inputRequests": {"sure": {"method": "elicitation/create", "params": {
                        "mode": "form", "message": "Sure?",
                        "requestedSchema": {"type": "object", "properties": {}}
                    }}}
                })
            }
            "tools/call" => {
                self.runs.fetch_add(1, Ordering::SeqCst);
                json!({
                    "content": [{"type": "text", "text": body["params"]["arguments"]["text"]}],
                    "isError": false
                })
            }
            _ => return ResponseTemplate::new(202),
        };
        ResponseTemplate::new(200)
            .set_body_json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result}))
    }
}

struct Fixture {
    manager: Arc<GatewayManager>,
    upstream: Upstream,
    _held: (tempfile::TempDir, MockServer),
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let server = MockServer::start().await;
        let upstream = Upstream::default();
        Mock::given(wiremock::matchers::any())
            .respond_with(upstream.clone())
            .mount(&server)
            .await;
        let config: labby_runtime::gateway_config::UpstreamConfig = serde_json::from_value(json!({
            "name": SERVER, "enabled": true, "url": format!("{}/mcp", server.uri()),
            "oauth": {
                "mode": "authorization_code_pkce",
                "registration": {"strategy": "preregistered", "client_id": "fixture"}
            }
        }))
        .unwrap();
        let store = labby_auth::sqlite::SqliteStore::open(dir.path().join("auth.sqlite"))
            .await
            .unwrap();
        let key = labby_auth::upstream::encryption::load_key(
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        )
        .unwrap();
        let callback = "https://lab.example.com/auth/upstream/callback".to_owned();
        let managers = Arc::new(dashmap::DashMap::new());
        managers.insert(
            SERVER.to_owned(),
            labby_auth::upstream::manager::UpstreamOauthManager::new(
                store.clone(),
                key.clone(),
                config.clone(),
                callback.clone(),
            ),
        );
        let cache = labby_auth::upstream::cache::OauthClientCache::new(Arc::clone(&managers));
        let runtime = GatewayRuntimeHandle::default();
        runtime
            .swap(Some(Arc::new(
                UpstreamPool::new().with_oauth_client_cache(cache.clone()),
            )))
            .await;
        let manager = GatewayManager::new(dir.path().join("config.toml"), runtime)
            .with_upstream_oauth_managers(managers)
            .with_oauth_client_cache(cache)
            .with_oauth_resources(store, key, callback)
            .with_sign_in_page(PAGE.parse().unwrap());
        manager.replace_config_for_tests(vec![config]).await;
        let fixture = Self {
            manager: Arc::new(manager),
            upstream,
            _held: (dir, server),
        };
        for subject in ["ana", SHARED_GATEWAY_OAUTH_SUBJECT] {
            sign_in(&fixture.manager, subject).await;
        }
        fixture
    }

    #[allow(clippy::result_large_err)]
    async fn call(
        &self,
        ctx: ExecCtx,
        caller: &CodeModeCaller,
    ) -> Result<Value, CodeModeCallError> {
        self.manager
            .call_tool(
                &format!("{SERVER}::add_note"),
                json!({"text": "milk"}),
                caller,
                CodeModeSurface::Mcp,
                &ToolScope::default(),
                ctx,
            )
            .await
            .map(|outcome| outcome.value)
    }
}

/// What the person does in the browser.
async fn sign_in(manager: &GatewayManager, subject: &str) {
    let begun = manager
        .begin_upstream_authorization(SERVER, subject)
        .await
        .unwrap();
    let query: HashMap<_, _> = url::Url::parse(&begun.authorization_url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    manager
        .complete_upstream_authorization_callback(SERVER, subject, "code", &query["state"])
        .await
        .unwrap();
}

fn ana() -> CodeModeCaller {
    CodeModeCaller::Scoped {
        capabilities: CodeModeCallerCapabilities {
            can_read: true,
            can_execute: true,
            can_use_snippets: true,
            is_admin: false,
        },
        sub: Some("ana".into()),
        host_context: Default::default(),
    }
}

/// An app whose person answers ACTION, and signs in if they accept.
struct App {
    manager: Arc<GatewayManager>,
    capabilities: Value,
    action: &'static str,
    asked: Mutex<Vec<Value>>,
}

impl CodeModeInputBroker for App {
    fn request_input(
        &self,
        requests: CodeModeInputRequests,
    ) -> BoxFuture<'_, Result<CodeModeInputResponses, CodeModeInputError>> {
        Box::pin(async move {
            let (key, request) = requests.into_iter().next().unwrap();
            self.asked.lock().unwrap().push(request);
            if self.action == "accept" {
                let manager = Arc::clone(&self.manager);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    sign_in(&manager, "ana").await;
                });
            }
            let mut action = self.action;
            if action == "deny" {
                let manager = Arc::clone(&self.manager);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    manager.sign_in_declined(SERVER, "ana");
                });
                action = "accept";
            }
            Ok(std::iter::once((key, json!({"action": action}))).collect())
        })
    }
    fn client_capabilities(&self) -> Option<Value> {
        Some(self.capabilities.clone())
    }
}

fn app(fixture: &Fixture, modes: Value, action: &'static str) -> (Arc<App>, ExecCtx) {
    let app = Arc::new(App {
        manager: Arc::clone(&fixture.manager),
        capabilities: json!({"elicitation": modes}),
        action,
        asked: Mutex::default(),
    });
    let clock = RunClock::new(tokio::time::Instant::now() + Duration::from_secs(60));
    let mut ctx = ExecCtx::none();
    ctx.input = Some(RunInput::new(app.clone(), clock));
    (app, ctx)
}

#[tokio::test]
async fn the_same_call_carries_on_after_the_sign_in() {
    let fixture = Fixture::new().await;
    let (_, ctx) = app(&fixture, json!({"url": {}}), "accept");
    fixture.call(ctx, &ana()).await.unwrap();
    assert_eq!(fixture.upstream.runs(), 1);

    // Two calls of one run ask once, whether the server refuses the request
    // or Labby already knows that the sign-in is gone.
    fixture.upstream.expire();
    let (app, ctx) = app(&fixture, json!({"url": {}}), "accept");
    let caller = ana();
    let calls = [ctx.clone(), ctx].map(|ctx| fixture.call(ctx, &caller));
    for answer in futures::future::join_all(calls).await {
        assert!(answer.unwrap().to_string().contains("milk"));
    }
    assert_eq!(fixture.upstream.runs(), 3);
    let asked = app.asked.lock().unwrap();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let params = &asked[0]["params"];
    assert_eq!(params["mode"], "url");
    assert!(params["url"].as_str().unwrap().starts_with(PAGE));
    assert!(params["message"].as_str().unwrap().contains(SERVER));
}

#[tokio::test]
async fn an_app_without_links_gets_instructions_that_work() {
    let fixture = Fixture::new().await;
    fixture.upstream.expire();
    let (app, ctx) = app(&fixture, json!({"form": {}}), "accept");
    let error = fixture.call(ctx, &ana()).await.unwrap_err();
    assert!(app.asked.lock().unwrap().is_empty());
    assert_eq!(error.kind(), "oauth_needs_reauth");
    assert_eq!(error.side_effects, CodeModeSideEffectRisk::NoneExpected);
    assert_eq!(
        error.recovery.action,
        CodeModeRecoveryAction::Reauthenticate
    );
    let shown = &error.message;
    let id = shown
        .split(PAGE)
        .nth(1)
        .unwrap()
        .split('\n')
        .next()
        .unwrap();
    assert_eq!(fixture.manager.sign_in_target(id).unwrap().subject, "ana");
    assert_eq!(fixture.upstream.runs(), 0);

    sign_in(&fixture.manager, "ana").await;
    fixture.call(ExecCtx::none(), &ana()).await.unwrap();
    assert_eq!(fixture.upstream.runs(), 1);
}

#[tokio::test]
async fn a_refusal_holds_for_the_run() {
    let fixture = Fixture::new().await;
    fixture.upstream.expire();
    let (app, ctx) = app(&fixture, json!({"url": {}}), "decline");
    for _ in 0..2 {
        let error = fixture.call(ctx.clone(), &ana()).await.unwrap_err();
        assert!(error.to_string().contains("declined"), "{error}");
    }
    assert_eq!(app.asked.lock().unwrap().len(), 1);
    assert_eq!(fixture.upstream.runs(), 0);
}

/// Pressing Deny on the server's page counts as much, though the next call
/// would get a new link. A later run may ask again.
#[tokio::test]
async fn a_refusal_on_the_servers_page_holds_for_the_run() {
    let fixture = Fixture::new().await;
    fixture.upstream.expire();
    let (first, ctx) = app(&fixture, json!({"url": {}}), "deny");
    for _ in 0..3 {
        let error = fixture.call(ctx.clone(), &ana()).await.unwrap_err();
        assert!(error.to_string().contains("declined"), "{error}");
    }
    assert_eq!(first.asked.lock().unwrap().len(), 1);
    drop(ctx);
    let (second, ctx) = app(&fixture, json!({"url": {}}), "deny");
    fixture.call(ctx, &ana()).await.unwrap_err();
    assert_eq!(second.asked.lock().unwrap().len(), 1);
    assert_eq!(fixture.manager.sign_in_links.asked_in_runs().len(), 1);
}

/// A server that refuses even a fresh sign-in is not asked about twice.
#[tokio::test]
async fn a_sign_in_that_does_not_help_is_not_asked_for_again() {
    let fixture = Fixture::new().await;
    fixture.upstream.refuses_all.store(1, Ordering::SeqCst);
    let (app, ctx) = app(&fixture, json!({"url": {}}), "accept");
    for _ in 0..2 {
        let error = fixture.call(ctx.clone(), &ana()).await.unwrap_err();
        assert_eq!(error.kind(), "oauth_needs_reauth");
        assert!(!error.message.contains("declined"), "{error}");
    }
    assert_eq!(app.asked.lock().unwrap().len(), 1, "the run asked again");
}

/// The call had begun, so nobody but the person can tell whether to repeat it.
#[tokio::test]
async fn a_sign_in_that_lapses_between_two_rounds_repeats_nothing() {
    let fixture = Fixture::new().await;
    // The newest token is hers.
    sign_in(&fixture.manager, "ana").await;
    fixture.upstream.lapses_midway.store(true, Ordering::SeqCst);
    let (app, ctx) = app(&fixture, json!({"form": {}, "url": {}}), "decline");
    let error = fixture.call(ctx, &ana()).await.unwrap_err();
    assert_eq!(app.asked.lock().unwrap().len(), 1, "only its own question");
    assert_eq!(app.asked.lock().unwrap()[0]["params"]["message"], "Sure?");
    assert_eq!(error.kind(), "oauth_needs_reauth");
    assert_eq!(error.side_effects, CodeModeSideEffectRisk::Possible);
    assert!(error.message.contains("may have run"), "{error}");
    assert!(error.message.contains(PAGE), "{error}");
    assert!(!error.recovery.guidance.contains("was not run"), "{error}");
}

#[tokio::test]
async fn the_shared_credential_needs_an_administrator() {
    let fixture = Fixture::new().await;
    fixture.upstream.expire();
    let error = fixture
        .call(ExecCtx::none(), &CodeModeCaller::TrustedLocal)
        .await
        .unwrap_err();
    assert!(error.message.contains("as an administrator"), "{error}");
    let shown = serde_json::to_value(&error).unwrap().to_string();
    assert!(
        shown.contains("sign_in_url") && shown.contains(PAGE),
        "{shown}"
    );
}
