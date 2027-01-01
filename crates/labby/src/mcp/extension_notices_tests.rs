//! Extensions Labby doesn't know, for servers that each person signs in to,
//! and their notices for clients on MCP 2026-07-28.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use labby_auth::upstream::cache::OauthClientCache;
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
use rmcp::transport::auth::{
    AuthClient, AuthorizationManager, CredentialStore as _, InMemoryCredentialStore,
    OAuthTokenResponse, StoredCredentials, VendorExtraTokenFields,
};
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
    layer: impl Fn(axum::Router) -> axum::Router,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = StreamableHttpService::new(
        move || Ok(make()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default().with_allowed_hosts(vec![address.to_string()]),
    );
    let app = layer(axum::Router::new().nest_service("/mcp", service));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/mcp")
}

struct Fixture {
    manager: Arc<GatewayManager>,
    peers: PeerRegistry,
    signed: Bus,
    shared: Bus,
}

/// Alice and Bob have each signed in to one server; the other needs no
/// sign-in. `pooled` turns off the connections per client.
async fn fixture(pooled: bool) -> Fixture {
    drop(rustls::crypto::ring::default_provider().install_default());
    let mut buses = Vec::new();
    let mut configs = Vec::new();
    for name in [SIGNED, SHARED] {
        let bus = Bus::new(16);
        let upstream = Upstream {
            name,
            bus: bus.clone(),
        };
        let url = serve(move || upstream.clone(), |app| app).await;
        let mut config = json!({"name": name, "url": url});
        if pooled {
            config["env"] = json!({"MCP_UPSTREAM_RELAY_MODE": "pooled"});
        }
        if name == SIGNED {
            config["oauth"] = json!({
                "mode": "authorization_code_pkce",
                "registration": {"strategy": "preregistered", "client_id": "fixture"},
            });
        }
        buses.push(bus);
        configs.push(serde_json::from_value::<crate::config::UpstreamConfig>(config).unwrap());
    }
    let cache = OauthClientCache::new(Arc::new(dashmap::DashMap::new()));
    for person in ["alice", "bob"] {
        let token = OAuthTokenResponse::new(
            oauth2::AccessToken::new(person.to_owned()),
            oauth2::basic::BasicTokenType::Bearer,
            VendorExtraTokenFields::default(),
        );
        let store = InMemoryCredentialStore::new();
        store
            .save(StoredCredentials::new(
                "fixture".to_owned(),
                Some(token),
                Vec::new(),
                None,
            ))
            .await
            .unwrap();
        let mut authorization = AuthorizationManager::new("http://localhost").await.unwrap();
        authorization.set_credential_store(store);
        let client = Arc::new(AuthClient::new(reqwest::Client::new(), authorization));
        cache.publish_prebuilt(&configs[0], person, client).unwrap();
    }
    let pool = Arc::new(UpstreamPool::new().with_oauth_client_cache(cache));
    pool.seed_lazy_upstreams(&configs).await;
    pool.ensure_tools_for_upstream(&configs[1], None, None)
        .await
        .expect("the shared server connects");
    let runtime = GatewayRuntimeHandle::default();
    runtime.swap(Some(pool)).await;
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            std::path::PathBuf::from("config.toml"),
            runtime,
        ),
    );
    let mut config = crate::config::LabConfig::default();
    config.upstream = configs;
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    let shared = buses.pop().unwrap();
    Fixture {
        manager,
        peers: Default::default(),
        signed: buses.pop().unwrap(),
        shared,
    }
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
    /// A Labby on HTTP that takes each request's token for the person's name.
    async fn labby(&self, route_scope: McpRouteScope) -> String {
        let server = LabMcpServer {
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
        };
        serve(
            move || LabMcpServer {
                relay_session_id: crate::mcp::server::next_relay_session_id(),
                ..server.clone()
            },
            |app| {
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
                                sub: person,
                                actor_key: None,
                                scopes: vec!["lab".to_owned()],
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
        let fixture = fixture(pooled).await;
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
    let fixture = fixture(false).await;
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
        let fixture = fixture(pooled).await;
        let url = fixture.labby(McpRouteScope::Root).await;
        let alice = app(&url, "alice", with_foo()).await;
        let bob = app(&url, "bob", with_foo()).await;
        let mut alice_hears = listen(&alice, FIELD).await;
        let mut bob_hears = listen(&bob, FIELD).await;
        assert!(alice_hears.acknowledged().extension_enabled(FIELD));
        listeners(&fixture.shared, 2).await;
        listeners(&fixture.signed, 1).await;

        if pooled {
            // The shared connection doesn't say what this app can do, so this
            // server, which wants to know, stays silent.
            assert_eq!(fixture.signed.receiver_count(), 1);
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
        tokio::time::timeout(Duration::from_secs(10), async {
            while fixture.signed.receiver_count() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the stream closes");
    }
}

/// An app that did not declare the extension hears nothing, and a route whose
/// servers have no extension does not confirm the field.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fields_are_confirmed_only_where_a_server_could_know_them() {
    let fixture = fixture(false).await;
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
}
