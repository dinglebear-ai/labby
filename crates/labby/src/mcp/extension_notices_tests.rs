//! Extensions Labby doesn't know, for servers that each person signs in to,
//! and their notices for clients on MCP 2026-07-28.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use labby_auth::upstream::cache::OauthClientCache;
use labby_auth::upstream::manager::UpstreamOauthManager;
use labby_codemode::{
    CodeModeCaller, CodeModeCallerCapabilities, CodeModeHost as _, CodeModeSurface, ToolScope,
};
use rmcp::model::{
    ClientCapabilities, ClientConfig, ClientRequest, CustomNotification, CustomRequest,
    CustomResult, DiscoverResult, ErrorCode, Implementation, JsonObject, ProtocolVersion,
    ServerCapabilities, ServerConfig, ServerNotification, ServerResult, SubscriptionFilter,
};
use rmcp::service::{
    ClientLifecycleMode, ClientServiceExt, RequestContext, RunningService, ServiceError,
    Subscription, SubscriptionContext,
};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use rmcp::{ClientHandler, ErrorData, RoleClient, RoleServer, ServerHandler};
use serde_json::{Value, json};

use crate::dispatch::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
use crate::dispatch::upstream::pool::UpstreamPool;
use crate::dispatch::upstream::pool::extensions::UPSTREAM_META_KEY;
use crate::mcp::peers::PeerRegistry;
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::server::LabMcpServer;

/// Each person signs in to this one.
const SIGNED: &str = "signed";
/// So they do to this one, which has trouble.
const STUCK: &str = "stuck";
/// Everybody shares this one.
const SHARED: &str = "shared";
const FOO: &str = "com.example/foo";
const FIELD: &str = "fooListChanged";
const CHANGED: &str = "notifications/foo/list_changed";

fn one(key: &str) -> Option<BTreeMap<String, JsonObject>> {
    Some([(key.to_owned(), JsonObject::new())].into_iter().collect())
}

/// Who an HTTP request says it is from, `nobody` without a token.
fn bearer(extensions: &rmcp::model::Extensions) -> String {
    extensions
        .get::<axum::http::request::Parts>()
        .and_then(|parts| parts.headers.get("authorization"))
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("nobody")
        .to_owned()
}

/// A notice for the listeners signed in as the first value.
type Bus = tokio::sync::broadcast::Sender<(String, &'static str)>;

#[derive(Clone)]
struct Upstream {
    name: &'static str,
    bus: Bus,
}

impl Upstream {
    /// Only Alice and the shared server's callers have the extension.
    fn config(&self, person: &str) -> ServerConfig {
        let mut capabilities = ServerCapabilities::default();
        if self.name == SHARED || person == "alice" {
            capabilities.extensions = one(FOO);
        }
        ServerConfig::new(capabilities)
    }
}

impl ServerHandler for Upstream {
    fn get_info(&self) -> ServerConfig {
        self.config("nobody")
    }

    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        Ok(DiscoverResult::from_server_info(
            vec![ProtocolVersion::V_2026_07_28],
            self.config(&bearer(&context.extensions)),
        ))
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        Ok(CustomResult::new(json!({
            "server": self.name,
            "method": request.method,
            "person": bearer(&context.extensions),
        })))
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        let mut accepted = SubscriptionFilter::default();
        if requested.extension_enabled(FIELD) {
            accepted.extensions.insert(FIELD.to_owned(), json!(true));
        }
        Some(accepted)
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        let person = bearer(&context.request_context().extensions);
        // A server sends an extension's notices only to clients that have it.
        let declared = context
            .request_context()
            .client_capabilities()
            .and_then(|capabilities| capabilities.extensions)
            .is_some_and(|extensions| extensions.contains_key(FOO));
        let mut notices = self.bus.subscribe();
        loop {
            tokio::select! {
                () = context.cancelled() => return Ok(()),
                Ok((to, method)) = notices.recv() => {
                    if declared && to == person {
                        let notice = CustomNotification::new(method, Some(json!({"to": to})));
                        context.sink().send_extension(FIELD, notice).await.ok();
                    }
                }
            }
        }
    }
}

async fn serve<S: ServerHandler + Clone>(
    make: impl Fn() -> S + Clone + Send + Sync + 'static,
    layer: impl Fn(axum::Router, &str) -> axum::Router,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = StreamableHttpService::new(
        move || Ok(make()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default().with_allowed_hosts(vec![address.to_string()]),
    );
    let app = layer(
        axum::Router::new().nest_service("/mcp", service),
        &format!("http://{address}"),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/mcp")
}

/// The sign-in pages of a server at ORIGIN. The code is the person's name, and
/// so is the token.
pub(crate) fn sign_in_pages(app: axum::Router, origin: &str) -> axum::Router {
    use axum::Json;
    use axum::routing::{get, post};
    let resource = json!({
        "resource": format!("{origin}/mcp"),
        "authorization_servers": [format!("{origin}/")],
    });
    let authority = json!({
        "issuer": format!("{origin}/"),
        "authorization_endpoint": format!("{origin}/authorize"),
        "token_endpoint": format!("{origin}/token"),
        "code_challenge_methods_supported": ["S256"],
    });
    app.route(
        "/.well-known/oauth-protected-resource/mcp",
        get(async move || Json(resource.clone())),
    )
    .route(
        "/.well-known/oauth-authorization-server",
        get(async move || Json(authority.clone())),
    )
    .route(
        "/token",
        post(async |body: String| {
            let person = url::form_urlencoded::parse(body.as_bytes())
                .find(|(name, _)| name == "code")
                .map(|(_, code)| code.into_owned());
            Json(json!({
                "access_token": person,
                "token_type": "Bearer",
                "expires_in": 3600,
                "refresh_token": "refresh",
            }))
        }),
    )
}

/// Sign PEOPLE in to a server with these pages.
pub(crate) async fn sign_in(oauth: &UpstreamOauthManager, people: &[&str]) {
    for person in people {
        let begun = oauth.begin_authorization(person).await.unwrap();
        let state = url::Url::parse(&begun.authorization_url)
            .unwrap()
            .query_pairs()
            .find(|(name, _)| name == "state")
            .map(|(_, state)| state.into_owned())
            .unwrap();
        oauth
            .complete_authorization_callback(person, person, &state)
            .await
            .unwrap();
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    manager: Arc<GatewayManager>,
    peers: PeerRegistry,
    /// Set it to end the trouble.
    recovered: Arc<std::sync::atomic::AtomicBool>,
    signed: Bus,
    shared: Bus,
}

/// How a fixture differs from the usual one.
#[derive(Default)]
struct With {
    /// No connections per client.
    pooled: bool,
    /// Alice has signed in to one more server, which has this trouble.
    trouble: Option<Trouble>,
}

#[derive(Clone, Copy)]
enum Trouble {
    NeverAnswers,
    AnswersWithAnError,
}

/// Alice and Bob have each signed in to one server; the other needs no sign-in,
/// but has a header, so that members may use it only while it is shared.
async fn fixture(with: With) -> Fixture {
    drop(rustls::crypto::ring::default_provider().install_default());
    let dir = tempfile::tempdir().unwrap();
    let store = labby_auth::sqlite::SqliteStore::open(dir.path().join("auth.db"))
        .await
        .unwrap();
    let key =
        labby_auth::upstream::encryption::load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
            .unwrap();
    let recovered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let managers = Arc::new(dashmap::DashMap::new());
    let mut buses = Vec::new();
    let mut configs = Vec::new();
    for (name, people) in [
        (SIGNED, &["alice", "bob"][..]),
        (SHARED, &[]),
        (STUCK, &["alice"]),
    ] {
        if name == STUCK && with.trouble.is_none() {
            continue;
        }
        let bus = Bus::new(16);
        let upstream = Upstream {
            name,
            bus: bus.clone(),
        };
        let url = serve(
            move || upstream.clone(),
            |app, origin| {
                let app = sign_in_pages(app, origin);
                let Some(trouble) = with.trouble.filter(|_| name == STUCK) else {
                    return app;
                };
                let recovered = Arc::clone(&recovered);
                app.layer(axum::middleware::from_fn(
                    move |request: axum::extract::Request, next: axum::middleware::Next| {
                        let recovered = Arc::clone(&recovered);
                        async move {
                            if request.uri().path() == "/mcp"
                                && !recovered.load(std::sync::atomic::Ordering::SeqCst)
                            {
                                match trouble {
                                    Trouble::NeverAnswers => std::future::pending().await,
                                    Trouble::AnswersWithAnError => {
                                        let error = axum::http::StatusCode::INTERNAL_SERVER_ERROR;
                                        return axum::response::IntoResponse::into_response(error);
                                    }
                                }
                            }
                            next.run(request).await
                        }
                    },
                ))
            },
        )
        .await;
        let mut config = json!({"name": name, "url": url});
        if with.pooled {
            config["env"] = json!({"MCP_UPSTREAM_RELAY_MODE": "pooled"});
        }
        if name == SHARED {
            config["headers"] = json!({"x-fixture": "1"});
            config["share_with_members"] = json!(true);
        } else {
            config["oauth"] = json!({
                "mode": "authorization_code_pkce",
                "registration": {"strategy": "preregistered", "client_id": "fixture"},
            });
        }
        let config = serde_json::from_value::<crate::config::UpstreamConfig>(config).unwrap();
        let oauth = UpstreamOauthManager::new(
            store.clone(),
            key.clone(),
            config.clone(),
            "http://127.0.0.1/callback".to_owned(),
        );
        sign_in(&oauth, people).await;
        if !people.is_empty() {
            managers.insert(name.to_owned(), oauth);
        }
        buses.push(bus);
        configs.push(config);
    }
    let cache = OauthClientCache::new(Arc::clone(&managers));
    let pool = Arc::new(UpstreamPool::new().with_oauth_client_cache(cache.clone()));
    pool.seed_lazy_upstreams(&configs).await;
    pool.ensure_tools_for_upstream(&configs[1], None, None)
        .await
        .expect("the shared server connects");
    let runtime = GatewayRuntimeHandle::default();
    runtime.swap(Some(pool)).await;
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            dir.path().join("config.toml"),
            runtime,
        )
        .with_upstream_oauth_managers(managers)
        .with_oauth_client_cache(cache),
    );
    let fixture = Fixture {
        _dir: dir,
        manager,
        peers: Default::default(),
        recovered,
        signed: buses[0].clone(),
        shared: buses[1].clone(),
    };
    fixture.configure(configs).await;
    fixture
}

#[derive(Clone)]
struct App(ClientCapabilities);

impl ClientHandler for App {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(self.0.clone(), Implementation::new("app", "1"))
    }
}

fn with_foo() -> ClientCapabilities {
    let mut capabilities = ClientCapabilities::default();
    capabilities.extensions = one(FOO);
    capabilities
}

impl Fixture {
    async fn configure(&self, upstreams: Vec<crate::config::UpstreamConfig>) {
        let config = crate::config::LabConfig {
            upstream: upstreams,
            ..Default::default()
        };
        self.manager
            .seed_config_unchecked_for_tests(config.to_gateway_config())
            .await;
    }

    /// A Labby on HTTP that takes each request's token for the person's name.
    fn server(&self, route_scope: McpRouteScope) -> LabMcpServer {
        LabMcpServer {
            noted_caller: Default::default(),
            installation_id: None,
            registry: Arc::new(crate::registry::build_default_registry()),
            access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
            file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
            gateway_manager: Some(Arc::clone(&self.manager)),
            peers: Arc::clone(&self.peers),
            code_mode_app_state: Default::default(),
            last_listed_tool_contract: Default::default(),
            route_runtime: Default::default(),
            client_registry: Default::default(),
            transport_label: "http",
            route_scope,
            relay_session_id: 0,
            code_mode_widget_callbacks_enabled_for_test: false,
        }
    }

    async fn labby(&self, route_scope: McpRouteScope) -> String {
        let server = self.server(route_scope);
        serve(
            move || LabMcpServer {
                noted_caller: Default::default(),
                relay_session_id: crate::mcp::server::next_relay_session_id(),
                ..server.clone()
            },
            |app, _| {
                app.layer(axum::middleware::from_fn(
                    async |mut request: axum::extract::Request, next: axum::middleware::Next| {
                        let person = request.headers()["authorization"]
                            .to_str()
                            .unwrap()
                            .trim_start_matches("Bearer ")
                            .to_owned();
                        request
                            .extensions_mut()
                            .insert(labby_auth::auth_context::AuthContext {
                                scopes: vec![match person.as_str() {
                                    "reader" => "lab:read".to_owned(),
                                    _ => "lab".to_owned(),
                                }],
                                sub: person,
                                actor_key: None,
                                issuer: "local".to_owned(),
                                via_session: false,
                                csrf_token: None,
                                email: None,
                            });
                        next.run(request).await
                    },
                ))
            },
        )
        .await
    }
}

async fn app(
    url: &str,
    person: &str,
    capabilities: ClientCapabilities,
) -> RunningService<RoleClient, App> {
    App(capabilities)
        .serve_with_lifecycle(
            StreamableHttpClientTransport::from_config(
                StreamableHttpClientTransportConfig::with_uri(url.to_owned()).auth_header(person),
            ),
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("the app connects to Labby")
}

async fn ask(
    app: &RunningService<RoleClient, App>,
    method: &str,
    server: Option<&str>,
) -> Result<Value, ErrorData> {
    let mut request = CustomRequest::new(method, Some(json!({})));
    if let Some(server) = server {
        rmcp::model::GetMeta::get_meta_mut(&mut request)
            .0
            .insert(UPSTREAM_META_KEY.to_owned(), json!(server));
    }
    match app
        .peer()
        .send_request(ClientRequest::CustomRequest(request))
        .await
    {
        Ok(ServerResult::CustomResult(result)) => Ok(result.0),
        Ok(other) => panic!("unexpected result {other:?}"),
        Err(ServiceError::McpError(error)) => Err(error),
        Err(error) => panic!("unexpected error {error}"),
    }
}

async fn listen(app: &RunningService<RoleClient, App>, field: &str) -> Subscription {
    let mut filter = SubscriptionFilter::default();
    filter.extensions.insert(field.to_owned(), json!(true));
    app.peer().listen(filter).await.expect("Labby listens")
}

async fn listeners(bus: &Bus, count: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while bus.receiver_count() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Labby opens a stream to the server");
}

async fn hears(subscription: &mut Subscription) -> CustomNotification {
    let notice = tokio::time::timeout(Duration::from_secs(10), subscription.next())
        .await
        .expect("a notice arrives")
        .unwrap()
        .expect("the stream stays open");
    let ServerNotification::CustomNotification(notice) = notice else {
        panic!("unexpected notice {notice:?}");
    };
    notice
}

async fn hears_nothing(subscription: &mut Subscription) {
    assert!(
        tokio::time::timeout(Duration::from_millis(300), subscription.next())
            .await
            .is_err()
    );
}

/// Labby has no stream to BUS's server left but COUNT.
async fn streams_end(bus: &Bus, count: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while bus.receiver_count() > count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the streams close");
}

fn sender(notice: &CustomNotification) -> Option<Value> {
    rmcp::model::GetMeta::get_meta(notice)
        .0
        .0
        .get(UPSTREAM_META_KEY)
        .cloned()
}

/// A request goes out under the sign-in of the person who made it, on both
/// kinds of connection, and what one person's sign-in offers is not offered to
/// another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_runs_under_the_callers_own_sign_in() {
    for pooled in [false, true] {
        let fixture = fixture(With {
            pooled,
            ..With::default()
        })
        .await;
        let url = fixture.labby(McpRouteScope::Root).await;
        let alice = app(&url, "alice", with_foo()).await;
        let bob = app(&url, "bob", with_foo()).await;

        let answer = ask(&alice, "foo/do", Some(SIGNED)).await.unwrap();
        assert_eq!(answer["server"], SIGNED, "pooled {pooled}");
        assert_eq!(answer["person"], "alice", "pooled {pooled}");

        // The server offers Bob nothing, and Alice's sign-in is no help.
        let refused = ask(&bob, "foo/do", Some(SIGNED)).await.unwrap_err();
        assert_eq!(refused.code, ErrorCode::INVALID_PARAMS, "pooled {pooled}");
        assert_eq!(refused.data.unwrap()["candidates"], json!([SHARED]));
        let shared = ask(&bob, "foo/do", None).await.unwrap();
        assert_eq!(shared["server"], SHARED);
        assert_eq!(shared["person"], "nobody", "no sign-in leaks to a server");

        // Alice now has two servers for the method, so she has to name one.
        let ambiguous = ask(&alice, "foo/do", None).await.unwrap_err();
        assert_eq!(
            ambiguous.data.unwrap()["candidates"],
            json!([SHARED, SIGNED])
        );
    }
}

/// Without a hint, a server that the person has not used yet is asked what it
/// offers before the method counts as unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_not_used_yet_is_found() {
    let fixture = fixture(With::default()).await;
    let url = fixture
        .labby(McpRouteScope::protected_subset(
            "mine",
            [SIGNED],
            Vec::<String>::new(),
            false,
        ))
        .await;
    let alice = app(&url, "alice", with_foo()).await;
    assert_eq!(
        ask(&alice, "foo/do", None).await.unwrap()["person"],
        "alice"
    );
    let bob = app(&url, "bob", with_foo()).await;
    let unknown = ask(&bob, "foo/do", None).await.unwrap_err();
    assert_eq!(unknown.code, ErrorCode::METHOD_NOT_FOUND);
    // Known now, so it is advertised to Alice only.
    for (person, offered) in [("alice", true), ("bob", false)] {
        let again = app(&url, person, with_foo()).await;
        let info = again.peer().peer_info().unwrap();
        let extensions = info.capabilities.extensions.clone().unwrap_or_default();
        assert_eq!(extensions.contains_key(FOO), offered, "{person}");
    }
}

/// A listening app hears the notices it asked for from the shared server and
/// from the person's own sign-in, marked with the server, and nobody else's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_listening_app_hears_its_own_notices() {
    for pooled in [false, true] {
        let fixture = fixture(With {
            pooled,
            ..With::default()
        })
        .await;
        let url = fixture.labby(McpRouteScope::Root).await;
        let alice = app(&url, "alice", with_foo()).await;
        let bob = app(&url, "bob", with_foo()).await;
        let mut alice_hears = listen(&alice, FIELD).await;
        let mut bob_hears = listen(&bob, FIELD).await;
        assert!(alice_hears.acknowledged().extension_enabled(FIELD));
        listeners(&fixture.shared, 2).await;
        listeners(&fixture.signed, 1).await;

        if pooled {
            // A connection that clients share doesn't say what this app can do,
            // so these servers, which want to know, stay silent.
            fixture.signed.send(("alice".to_owned(), CHANGED)).unwrap();
            fixture.shared.send(("nobody".to_owned(), CHANGED)).unwrap();
            hears_nothing(&mut alice_hears).await;
            continue;
        }
        fixture.signed.send(("alice".to_owned(), CHANGED)).unwrap();
        let notice = hears(&mut alice_hears).await;
        assert_eq!(notice.method, CHANGED);
        assert_eq!(sender(&notice), Some(json!(SIGNED)));

        // A notice outside what the app declared is dropped, and the next one
        // is the first thing that either of them hears.
        fixture
            .shared
            .send(("nobody".to_owned(), "notifications/other/changed"))
            .unwrap();
        fixture.shared.send(("nobody".to_owned(), CHANGED)).unwrap();
        for hearing in [&mut alice_hears, &mut bob_hears] {
            let notice = hears(hearing).await;
            assert_eq!(notice.method, CHANGED);
            assert_eq!(sender(&notice), Some(json!(SHARED)));
        }

        // Signing out ends Alice's stream to that server.
        fixture
            .manager
            .current_pool()
            .await
            .unwrap()
            .invalidate_oauth_subject_sessions(SIGNED, "alice", "test")
            .await;
        streams_end(&fixture.signed, 0).await;

        // An app that goes away takes its connections to the servers with it.
        assert_eq!(fixture.shared.receiver_count(), 2);
        drop(bob_hears);
        bob.cancel().await.unwrap();
        streams_end(&fixture.shared, 1).await;
    }
}

/// An app that did not declare the extension hears nothing, and a route whose
/// servers have no extension does not confirm the field.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fields_are_confirmed_only_where_a_server_could_know_them() {
    let fixture = fixture(With::default()).await;
    let root = fixture.labby(McpRouteScope::Root).await;
    let plain = app(&root, "alice", ClientCapabilities::default()).await;
    let _hears = listen(&plain, FIELD).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.shared.receiver_count(), 0);
    assert_eq!(fixture.signed.receiver_count(), 0);

    let empty = fixture
        .labby(McpRouteScope::protected_subset(
            "empty",
            ["elsewhere"],
            Vec::<String>::new(),
            false,
        ))
        .await;
    let app = app(&empty, "alice", with_foo()).await;
    let hears = listen(&app, FIELD).await;
    assert!(hears.acknowledged().extensions.is_empty());

    // What a server that is not connected declares is not known, such as right
    // after a start.
    let server = fixture.server(McpRouteScope::protected_subset(
        "shared",
        [SHARED],
        Vec::<String>::new(),
        false,
    ));
    let mut asks = SubscriptionFilter::default();
    asks.extensions.insert(FIELD.to_owned(), json!(true));
    let pool = fixture.manager.current_pool_sync().unwrap();
    pool.drain_for_swap("test").await;
    assert!(!pool.is_connected_now(SHARED));
    assert_eq!(server.accepted_extension_fields(&asks).len(), 1);
}

/// Rights are read again while an app listens: a server that is no longer shared
/// with members goes silent for them at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_no_longer_shared_goes_silent() {
    let fixture = fixture(With::default()).await;
    let url = fixture.labby(McpRouteScope::Root).await;
    let bob = app(&url, "bob", with_foo()).await;
    let mut bob_hears = listen(&bob, FIELD).await;
    listeners(&fixture.shared, 1).await;
    fixture.shared.send(("nobody".to_owned(), CHANGED)).unwrap();
    assert_eq!(sender(&hears(&mut bob_hears).await), Some(json!(SHARED)));

    let mut configs = fixture.manager.current_config().await.upstream;
    for config in &mut configs {
        config.share_with_members = false;
    }
    fixture.configure(configs).await;
    fixture.shared.send(("nobody".to_owned(), CHANGED)).unwrap();
    hears_nothing(&mut bob_hears).await;
    streams_end(&fixture.shared, 0).await;
}

/// Without the right to execute, or without a sign-in, nothing is opened for a
/// listening app that the same person could not ask for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listening_needs_the_rights_and_the_sign_in_that_asking_needs() {
    let fixture = fixture(With::default()).await;
    let url = fixture.labby(McpRouteScope::Root).await;
    let reader = app(&url, "reader", with_foo()).await;
    let _hears = listen(&reader, FIELD).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.shared.receiver_count(), 0);

    let carol = app(&url, "carol", with_foo()).await;
    let _hears = listen(&carol, FIELD).await;
    listeners(&fixture.shared, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fixture.signed.receiver_count(), 0);
}

/// A server that never answers holds up neither the others nor the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stuck_server_does_not_silence_the_others() {
    let fixture = fixture(With {
        trouble: Some(Trouble::NeverAnswers),
        ..With::default()
    })
    .await;
    let url = fixture.labby(McpRouteScope::Root).await;
    let alice = app(&url, "alice", with_foo()).await;
    let mut alice_hears = listen(&alice, FIELD).await;
    listeners(&fixture.shared, 1).await;
    listeners(&fixture.signed, 1).await;
    fixture.signed.send(("alice".to_owned(), CHANGED)).unwrap();
    assert_eq!(sender(&hears(&mut alice_hears).await), Some(json!(SIGNED)));
    fixture.shared.send(("nobody".to_owned(), CHANGED)).unwrap();
    assert_eq!(sender(&hears(&mut alice_hears).await), Some(json!(SHARED)));
}

/// A server on an older version pushes its notices on the shared connection, and
/// a listening app gets those it asked for. From a newer one they are not for
/// everybody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_listening_app_hears_what_an_older_server_pushes() {
    let fixture = fixture(With::default()).await;
    let url = fixture.labby(McpRouteScope::Root).await;
    let bob = app(&url, "bob", with_foo()).await;
    let mut bob_hears = listen(&bob, FIELD).await;
    listeners(&fixture.shared, 1).await;
    for (older, method) in [
        (false, CHANGED),
        (true, "notifications/foo/unasked"),
        (true, CHANGED),
    ] {
        let notice = CustomNotification::new(method, Some(json!({"older": older})));
        crate::mcp::extension_proxy::notify_extension_peers(&fixture.peers, SHARED, older, notice)
            .await;
    }
    let notice = hears(&mut bob_hears).await;
    assert_eq!(notice.method, CHANGED);
    assert_eq!(notice.params.unwrap()["older"], true);
    hears_nothing(&mut bob_hears).await;
}

/// `codemode.request` follows the rules of a direct request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_script_asks_with_the_persons_own_rights() {
    let fixture = fixture(With::default()).await;
    let ask = async |person: &str, can_execute: bool, server: &str, method: &str| {
        let caller = CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: CodeModeCallerCapabilities {
                can_read: true,
                can_execute,
                can_use_snippets: false,
                is_admin: false,
            },
            sub: Some(person.to_owned()),
        };
        fixture
            .manager
            .extension_request(
                server.to_owned(),
                method.to_owned(),
                json!({}),
                &caller,
                CodeModeSurface::Mcp,
                &ToolScope::default(),
                labby_codemode::ExecCtx::none(),
            )
            .await
            .map_err(|error| error.kind().to_owned())
    };
    let own = ask("alice", true, SIGNED, "foo/do").await.unwrap();
    assert_eq!(own["person"], "alice");
    let shared = ask("alice", true, SHARED, "foo/do").await.unwrap();
    assert_eq!(shared["person"], "nobody");
    for (person, can_execute, server, method, kind) in [
        // The server offers Bob nothing, and Carol never signed in.
        ("bob", true, SIGNED, "foo/do", "unknown_method"),
        ("carol", true, SIGNED, "foo/do", "unknown_method"),
        ("alice", false, SIGNED, "foo/do", "forbidden"),
        ("alice", true, SIGNED, "skills/list", "invalid_param"),
        ("alice", true, SIGNED, "tools/call", "invalid_param"),
        ("alice", true, "elsewhere", "foo/do", "not_found"),
    ] {
        assert_eq!(
            ask(person, can_execute, server, method).await.unwrap_err(),
            kind,
            "{person} {server} {method}"
        );
    }
}

/// A server that failed is not tried for every request, but one that names it
/// gets through as soon as it works again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_recovered_answers_when_named() {
    let fixture = fixture(With {
        trouble: Some(Trouble::AnswersWithAnError),
        ..With::default()
    })
    .await;
    let url = fixture.labby(McpRouteScope::Root).await;
    let alice = app(&url, "alice", with_foo()).await;
    // No known server has this, so all of hers are tried.
    let unknown = ask(&alice, "bar/do", None).await.unwrap_err();
    assert_eq!(unknown.code, ErrorCode::METHOD_NOT_FOUND);
    fixture
        .recovered
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let ambiguous = ask(&alice, "foo/do", None).await.unwrap_err();
    assert_eq!(
        ambiguous.data.unwrap()["candidates"],
        json!([SHARED, SIGNED])
    );
    let named = ask(&alice, "foo/do", Some(STUCK)).await.unwrap();
    assert_eq!(named["server"], STUCK);
    assert_eq!(named["person"], "alice");
}
