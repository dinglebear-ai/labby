use super::why_not_subscribable;

#[test]
fn every_kind_of_resource_says_why_it_is_not_followed() {
    for (uri, reason) in [
        ("lab://catalog", "does not change"),
        ("lab://contracts/agent-error", "does not change"),
        ("lab://gateway/actions", "does not change"),
        ("lab://gateway/alpha/schema", "lab://gateway/servers"),
        ("lab://upstream/alpha/file:///a", "no connected server"),
        ("stash://me/tree/work", "stash://me/files/<id>"),
        ("skill://labby/x/SKILL.md", "resourcesListChanged"),
        ("lab://nonsense", "delivers no updates"),
    ] {
        assert!(why_not_subscribable(uri).contains(reason), "{uri}");
    }
}

#[cfg(feature = "gateway")]
#[test]
fn the_bridge_knows_what_no_labby_follows() {
    use super::is_never_followed;
    for uri in [
        "lab://catalog",
        "lab://gateway/actions",
        "lab://gateway/alpha/schema",
    ] {
        assert!(is_never_followed(uri), "{uri}");
    }
    for uri in [
        "lab://gateway/status",
        "lab://capabilities",
        "lab://upstream/alpha/lab://gateway/actions",
        "stash://me/files/01",
    ] {
        assert!(!is_never_followed(uri), "{uri}");
    }
}

// The test helpers of the gateway crate come with `proxy-testkit`.
#[cfg(all(feature = "gateway", feature = "proxy-testkit"))]
mod gateway {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use futures::StreamExt as _;
    use labby_auth::auth_context::AuthContext;
    use rmcp::RoleServer;
    use rmcp::model::SubscriptionFilter;
    use rmcp::service::{RequestContext, ServiceExt as _};
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
    use tokio::time::Instant;
    use tower::ServiceExt as _;

    use super::super::{OwnDocuments, PAUSE, Pace, SIGN_IN, UNCHECKED};
    use crate::dispatch::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
    use crate::dispatch::upstream::pool::UpstreamPool;
    use crate::mcp::route_scope::McpRouteScope;
    use crate::mcp::server::LabMcpServer;

    const STATUS: &str = "lab://gateway/status";
    const SERVERS: &str = "lab://gateway/servers";
    const UPDATED: &str = "notifications/resources/updated";
    /// Many comparisons, and well within the pause between two notices.
    const SOON: Duration = Duration::from_millis(400);

    #[test]
    fn a_change_is_told_at_once_and_the_next_after_the_pause() {
        let mut pace = Pace::default();
        let start = Instant::now();
        // In tenths of the pause between two notices.
        let at = |tenths: u32| start + PAUSE * tenths / 10;
        let says = |what: u8| Some([what; 32]);
        assert!(
            pace.due(STATUS, says(1), at(0)),
            "it may have changed before"
        );
        assert!(!pace.due(STATUS, says(1), at(1)));
        assert!(pace.due(STATUS, says(2), at(2)), "the first needs no pause");
        // In and out, and back to what was told: an app may have read between.
        assert!(!pace.due(STATUS, says(1), at(3)));
        assert!(!pace.due(STATUS, says(2), at(4)));
        assert!(pace.due(STATUS, says(2), at(12)));
        assert!(!pace.due(STATUS, says(2), at(40)));
        // One that cannot be read any more has changed.
        assert!(pace.due(STATUS, None, at(41)));
        // One that did not get through is owed, and not at once.
        pace.still_owed(STATUS);
        let failed = Instant::now();
        assert!(!pace.due(STATUS, None, failed));
        assert!(pace.due(STATUS, None, failed + PAUSE * 2));
        pace.keep(&[]);
        assert!(pace.due(STATUS, None, at(42)));
    }

    fn upstream(name: &str) -> crate::config::UpstreamConfig {
        serde_json::from_value(json!({
            "name": name, "enabled": true, "url": "http://127.0.0.1:9/mcp",
            // Listing resources would otherwise try to connect.
            "proxy_resources": false,
        }))
        .unwrap()
    }

    struct Labby {
        manager: Arc<GatewayManager>,
        pool: Arc<UpstreamPool>,
        directory: tempfile::TempDir,
    }

    async fn labby() -> Labby {
        let directory = tempfile::tempdir().unwrap();
        let runtime = GatewayRuntimeHandle::default();
        let pool = Arc::new(UpstreamPool::new());
        pool.seed_lazy_upstreams(&[upstream("alpha")]).await;
        runtime.swap(Some(Arc::clone(&pool))).await;
        let manager = Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                directory.path().join("config.toml"),
                runtime,
            ),
        );
        manager
            .replace_config_for_tests(vec![upstream("alpha")])
            .await;
        Labby {
            manager,
            pool,
            directory,
        }
    }

    impl Labby {
        async fn fails(&self, error: &str) {
            self.pool
                .set_tool_last_error_for_tests("alpha", Some(error.to_owned()))
                .await;
        }

        fn server(
            &self,
            transport_label: &'static str,
            route_scope: McpRouteScope,
        ) -> LabMcpServer {
            LabMcpServer {
                installation_id: None,
                registry: Arc::new(crate::registry::ToolRegistry::new()),
                access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
                file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
                gateway_manager: Some(Arc::clone(&self.manager)),
                peers: Default::default(),
                code_mode_app_state: Default::default(),
                last_listed_tool_contract: Default::default(),
                route_runtime: Default::default(),
                client_registry: Default::default(),
                transport_label,
                route_scope,
                relay_session_id: 7,
                noted_caller: Default::default(),
                code_mode_widget_callbacks_enabled_for_test: false,
            }
        }

        async fn listen(&self, wanted: Value) -> axum::body::BodyDataStream {
            self.listen_as(None, wanted).await
        }

        async fn listen_as(
            &self,
            member: Option<AuthContext>,
            wanted: Value,
        ) -> axum::body::BodyDataStream {
            let token = ulid::Ulid::new().to_string();
            self.listen_with(None, &token, member, wanted).await
        }

        async fn listen_with(
            &self,
            sign_in: Option<&labby_auth::state::AuthState>,
            token: &str,
            member: Option<AuthContext>,
            wanted: Value,
        ) -> axum::body::BodyDataStream {
            let state = crate::api::AppState::new().with_gateway_manager(Arc::clone(&self.manager));
            let router = crate::cli::serve::build_http_router(
                state,
                // The token of this installation is an administrator's.
                (member.is_none() && sign_in.is_none()).then(|| token.to_owned()),
                sign_in.cloned(),
                &crate::config::McpPreferences::default(),
                &[],
                crate::mcp::peers::PeerNotifier::default(),
                true,
                false,
            )
            .unwrap();
            let call = json!({
                "jsonrpc": "2.0", "id": 7, "method": "subscriptions/listen",
                "params": {
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                        "io.modelcontextprotocol/clientInfo": {"name": "fixture", "version": "1"},
                        "io.modelcontextprotocol/clientCapabilities": {},
                    },
                    "notifications": wanted,
                }
            });
            let mut request = Request::post("/mcp")
                .header("host", "localhost")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2026-07-28")
                .header("mcp-method", "subscriptions/listen")
                .body(Body::from(call.to_string()))
                .unwrap();
            if let Some(member) = member {
                request.extensions_mut().insert(member);
            }
            let response = router.oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            response.into_body().into_data_stream()
        }
    }

    /// What the stream says within `time`, and whether it ended.
    async fn heard(stream: &mut axum::body::BodyDataStream, time: Duration) -> (String, bool) {
        let mut observed = Vec::new();
        let until = Instant::now() + time;
        loop {
            match tokio::time::timeout_at(until, stream.next()).await {
                Ok(Some(chunk)) => observed.extend_from_slice(&chunk.unwrap()),
                ended => {
                    let text = String::from_utf8_lossy(&observed).into_owned();
                    return (text, ended.is_ok());
                }
            }
        }
    }

    #[tokio::test]
    async fn an_app_hears_when_the_status_and_the_server_list_change() {
        let labby = labby().await;
        let mut stream = labby
            .listen(json!({"resourceSubscriptions": [STATUS, SERVERS, "lab://catalog", STATUS]}))
            .await;
        let (opened, ended) = heard(&mut stream, SOON).await;
        assert!(!ended, "{opened}");
        let acknowledged = opened
            .lines()
            .find(|line| line.contains("acknowledged"))
            .unwrap();
        assert!(acknowledged.contains(STATUS) && acknowledged.contains(SERVERS));
        assert!(!acknowledged.contains("lab://catalog"), "{acknowledged}");
        // Once each: the app may have read before it listened.
        assert_eq!(opened.matches(UPDATED).count(), 2, "{opened}");
        let (quiet, _) = heard(&mut stream, SOON).await;
        assert!(!quiet.contains(UPDATED), "{quiet}");

        labby.fails("connection refused").await;
        let (told, _) = heard(&mut stream, SOON).await;
        assert_eq!(told.matches(UPDATED).count(), 2, "{told}");
        // In and out many times a minute is one notice more for each.
        for round in 0..5 {
            labby.fails(&format!("connection refused {round}")).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let (told, _) = heard(&mut stream, PAUSE * 2).await;
        assert_eq!(told.matches(UPDATED).count(), 2, "{told}");
    }

    #[tokio::test]
    async fn a_subscription_to_nothing_that_can_be_followed_ends_with_the_reason() {
        let labby = labby().await;
        let mut stream = labby
            .listen(
                json!({"resourceSubscriptions": ["lab://catalog", "lab://gateway/alpha/schema"]}),
            )
            .await;
        let (told, ended) = heard(&mut stream, Duration::from_secs(5)).await;
        assert!(ended, "{told}");
        assert!(
            told.contains("`lab://catalog`: it does not change while Labby runs")
                && told.contains("\"error\"")
                && told.contains("invalid_param"),
            "{told}"
        );
        // With something else to hear, it stays.
        let mut stream = labby
            .listen(json!({"resourceSubscriptions": ["lab://catalog"], "toolsListChanged": true}))
            .await;
        assert!(!heard(&mut stream, Duration::from_millis(300)).await.1);
    }

    #[tokio::test]
    async fn who_may_read_only_a_part_is_promised_only_that_part() {
        let labby = labby().await;
        let wanted = json!({"resourceSubscriptions": [STATUS, SERVERS], "toolsListChanged": true});
        let mut stream = labby
            .listen_as(Some(signed_in(&["lab:read"])), wanted)
            .await;
        let (opened, ended) = heard(&mut stream, SOON).await;
        assert!(!ended, "{opened}");
        assert!(!opened.contains(STATUS), "{opened}");
        assert!(opened.contains(SERVERS), "{opened}");
        // With nothing else to hear, it ends with the reason.
        let wanted = json!({"resourceSubscriptions": [STATUS]});
        let mut stream = labby
            .listen_as(Some(signed_in(&["lab:read"])), wanted)
            .await;
        let (told, ended) = heard(&mut stream, Duration::from_secs(5)).await;
        assert!(ended, "{told}");
        assert!(
            told.contains("forbidden") && told.contains("you may not read it"),
            "{told}"
        );
    }

    #[tokio::test]
    async fn a_listing_says_what_this_caller_can_follow() {
        let labby = labby().await;
        let (transport, _client) = tokio::io::duplex(64);
        let legacy: rmcp::model::InitializeRequestParams = serde_json::from_value(json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "fixture", "version": "1"},
        }))
        .unwrap();
        let old = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            labby.server("http", McpRouteScope::Root),
            transport,
            Some(legacy),
        );
        let (transport, _client) = tokio::io::duplex(64);
        let new = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            labby.server("http", McpRouteScope::Root),
            transport,
            None,
        );
        let says = |peer: &rmcp::Peer<RoleServer>, scopes: &[&str]| {
            use labby_gateway::gateway::operator_resources::listed;
            let mut listed = [listed(STATUS, None), listed(SERVERS, None)];
            let context = context(peer.clone(), scopes);
            new.service()
                .say_what_can_be_followed(&mut listed, &context);
            listed.map(|resource| {
                resource.meta.unwrap().0["ai.dinglebear.labby/subscribable"] == true
            })
        };
        let administrator = ["lab:read", "lab:admin"];
        assert_eq!(says(new.peer(), &administrator), [true, true]);
        assert_eq!(says(new.peer(), &["lab:read"]), [false, true]);
        // Nothing can be sent to an older client over HTTP.
        assert_eq!(says(old.peer(), &administrator), [false, false]);
    }

    const PUBLIC: &str = "https://lab.example.com";

    /// A Labby that people sign in to with OAuth, and one grant of theirs.
    struct SignIn {
        auth: labby_auth::state::AuthState,
        family: Option<String>,
        _directory: tempfile::TempDir,
    }

    impl SignIn {
        async fn new(scope: &str) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().canonicalize().unwrap();
            let key = labby_auth::at_rest::TokenEncryptionKey::from_encoded(&"11".repeat(32));
            let auth = labby_auth::state::AuthState::new(labby_auth::config::AuthConfig {
                mode: labby_auth::config::AuthMode::OAuth,
                public_url: Some(PUBLIC.parse().unwrap()),
                sqlite_path: root.join("auth.db"),
                key_path: root.join("auth-key.pem"),
                admin_emails: vec!["owner@corp.example".into()],
                google: labby_auth::config::GoogleConfig {
                    client_id: "client".into(),
                    client_secret: "secret".into(),
                    ..Default::default()
                },
                token_encryption_key: Some(key.unwrap()),
                ..Default::default()
            })
            .await
            .unwrap();
            let now = labby_auth::util::now_unix();
            let client = labby_auth::types::RegisteredClient {
                client_id: "app".into(),
                redirect_uris: vec!["http://127.0.0.1:7777/callback".into()],
                created_at: now,
                token_endpoint_auth_method: "none".into(),
                token_endpoint_auth_methods: Vec::new(),
                jwks: None,
                jwks_uri: None,
                dpop_bound_access_tokens: false,
            };
            auth.store.register_client(client).await.unwrap();
            let grant = labby_auth::types::RefreshTokenRow {
                refresh_token: "made-up".into(),
                client_id: "app".into(),
                subject: "someone".into(),
                resource: format!("{PUBLIC}/mcp"),
                scope: scope.into(),
                provider_refresh_token: None,
                created_at: now,
                expires_at: now + 3600,
            };
            auth.store.upsert_refresh_token(grant).await.unwrap();
            let family = auth.store.refresh_grant_family("made-up").await.unwrap();
            assert!(family.is_some());
            let sign_in = Self {
                auth,
                family,
                _directory: directory,
            };
            sign_in.is("owner@corp.example").await;
            sign_in
        }

        async fn is(&self, email: &str) {
            self.auth
                .store
                .upsert_google_provider_credential("someone", Some(email), "made-up")
                .await
                .unwrap();
        }

        fn token(&self, scope: &str, grant_family: Option<String>) -> String {
            let now = usize::try_from(labby_auth::util::now_unix()).unwrap();
            self.auth
                .signing_keys
                .issue_access_token(&labby_auth::jwt::AccessClaims {
                    iss: PUBLIC.into(),
                    sub: "someone".into(),
                    aud: format!("{PUBLIC}/mcp"),
                    exp: now + 3600,
                    iat: now,
                    jti: "made-up".into(),
                    scope: scope.into(),
                    azp: "app".into(),
                    identity_issuer: Some(self.auth.inbound_provider_binding().identity_issuer),
                    grant_family,
                    ..Default::default()
                })
                .unwrap()
        }
    }

    #[tokio::test]
    async fn a_follow_ends_with_the_rights_of_an_administrator() {
        let labby = labby().await;
        for uri in [STATUS, SERVERS] {
            let sign_in = SignIn::new("lab:admin").await;
            let token = sign_in.token("lab:admin", sign_in.family.clone());
            let wanted = json!({"resourceSubscriptions": [uri]});
            let mut stream = labby
                .listen_with(Some(&sign_in.auth), &token, None, wanted)
                .await;
            let (opened, ended) = heard(&mut stream, SIGN_IN * 3).await;
            assert!(opened.contains(UPDATED) && !ended, "{opened}");
            // The access token itself still has an hour to go.
            sign_in.is("gone@corp.example").await;
            let (told, ended) = heard(&mut stream, Duration::from_secs(5)).await;
            assert!(ended && told.contains("forbidden"), "{told}");
        }
    }

    #[tokio::test]
    async fn a_sign_in_that_cannot_be_checked_again_ends_without_an_error() {
        let labby = labby().await;
        let sign_in = SignIn::new("lab:admin").await;
        let token = sign_in.token("lab:admin", None);
        let wanted = json!({"resourceSubscriptions": [STATUS]});
        let mut stream = labby
            .listen_with(Some(&sign_in.auth), &token, None, wanted)
            .await;
        let (opened, ended) = heard(&mut stream, SIGN_IN * 3).await;
        assert!(opened.contains(UPDATED) && !ended, "{opened}");
        let (told, ended) = heard(&mut stream, UNCHECKED * 2).await;
        assert!(ended && !told.contains("\"error\""), "{told}");
    }

    #[tokio::test]
    async fn the_sign_in_of_a_member_is_known_before_the_acknowledgment() {
        let labby = labby().await;
        let sign_in = SignIn::new("lab:read").await;
        let token = sign_in.token("lab:read", sign_in.family.clone());
        let wanted = json!({"resourceSubscriptions": [STATUS, SERVERS]});
        let mut stream = labby
            .listen_with(Some(&sign_in.auth), &token, None, wanted)
            .await;
        let (opened, ended) = heard(&mut stream, SOON).await;
        assert!(!ended && !opened.contains(STATUS), "{opened}");
        assert!(opened.contains(SERVERS), "{opened}");
    }

    #[tokio::test]
    async fn a_member_is_not_promised_a_resource_of_a_server_for_administrators() {
        let labby = labby().await;
        let mut server = labby.server("http", McpRouteScope::Root);
        let owners = |name: &str| std::iter::once(name.to_owned()).collect();
        let delivered = [
            ("lab://upstream/alpha/a".to_owned(), owners("alpha")),
            ("lab://upstream/beta/b".to_owned(), owners("beta")),
        ]
        .into();
        assert!(server.resource_uri_deliverable("lab://upstream/beta/b", &delivered));
        server.noted_caller.member = Some(McpRouteScope::MemberRoot {
            upstreams: owners("alpha"),
            admin_only: owners("beta"),
        });
        assert!(server.resource_uri_deliverable("lab://upstream/alpha/a", &delivered));
        assert!(!server.resource_uri_deliverable("lab://upstream/beta/b", &delivered));
    }

    fn signed_in(scopes: &[&str]) -> AuthContext {
        AuthContext {
            sub: "someone".to_owned(),
            actor_key: None,
            scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            issuer: "https://lab.example.com".to_owned(),
            via_session: false,
            csrf_token: None,
            email: None,
        }
    }

    fn context(peer: rmcp::Peer<RoleServer>, scopes: &[&str]) -> RequestContext<RoleServer> {
        let mut context = RequestContext::new(rmcp::model::NumberOrString::Number(1), peer);
        let mut parts = Request::new(()).into_parts().0;
        parts.extensions.insert(signed_in(scopes));
        context.extensions.insert(parts);
        context
    }

    #[tokio::test]
    async fn only_who_may_read_a_document_may_follow_it() {
        let labby = labby().await;
        let (transport, _client) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            labby.server("http", McpRouteScope::Root),
            transport,
            None,
        );
        let server = running.service();
        let asked = |scopes: &[&str], uris: &[&str]| {
            let uris: Vec<String> = uris.iter().map(|uri| (*uri).to_owned()).collect();
            server.check_own_resources(&uris, &context(running.peer().clone(), scopes))
        };
        assert!(asked(&["lab:read", "lab:admin"], &[STATUS, SERVERS]).is_ok());
        assert!(asked(&["lab:read"], &[SERVERS]).is_ok());
        let refused = asked(&["lab:read"], &[SERVERS, STATUS]).unwrap_err();
        assert!(refused.message.contains(STATUS), "{refused:?}");
        assert_eq!(refused.data.unwrap()["kind"], "forbidden");

        // Someone bound to a project reads none of them.
        for (caller, status, servers) in [
            (OwnDocuments::None, false, false),
            (OwnDocuments::Servers, false, true),
            (OwnDocuments::All, true, true),
        ] {
            assert_eq!(server.may_follow_own(STATUS, caller), status, "{caller:?}");
            assert_eq!(
                server.may_follow_own(SERVERS, caller),
                servers,
                "{caller:?}"
            );
        }

        // On a route of its own, only the servers of that route are followed.
        let route =
            McpRouteScope::protected_subset("one", ["alpha"], std::iter::empty::<&str>(), false);
        let narrowed = labby.server("http", route);
        assert!(!narrowed.own_resource_subscribable(STATUS));
        assert!(!narrowed.own_resource_subscribable("lab://gateway/alpha/schema"));
        // Nor does an acknowledgment promise what nobody would deliver.
        use rmcp::ServerHandler as _;
        let accepted = narrowed
            .accepted_subscription_filter(
                &SubscriptionFilter::builder()
                    .resource_subscriptions([STATUS])
                    .build(),
            )
            .unwrap();
        assert_eq!(accepted.resource_subscriptions, None);
    }

    #[tokio::test]
    async fn labbys_resources_say_when_they_changed_for_whom_and_if_they_can_be_followed() {
        let labby = labby().await;
        let (transport, _client) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            labby.server("http", McpRouteScope::Root),
            transport,
            None,
        );
        let list = || async {
            let context = context(running.peer().clone(), &["lab:read", "lab:admin"]);
            let listed = running
                .service()
                .list_resources_impl(None, context)
                .await
                .unwrap();
            serde_json::to_value(listed.resources).unwrap()
        };
        let find = |listed: &Value, uri: &str| {
            let mut found = listed.as_array().unwrap().iter();
            found
                .find(|resource| resource["uri"] == uri)
                .unwrap()
                .clone()
        };
        let before = list().await;
        for resource in before.as_array().unwrap() {
            let hints = &resource["annotations"];
            assert!(hints["priority"].is_number(), "{resource}");
            assert!(hints["audience"].is_array(), "{resource}");
            let live = [
                STATUS,
                SERVERS,
                "lab://gateway/limits",
                "lab://capabilities",
            ]
            .contains(&resource["uri"].as_str().unwrap());
            // The `_meta` of a skill is its author's.
            let said = if resource["uri"].as_str().unwrap().starts_with("skill://") {
                Value::Null
            } else {
                live.into()
            };
            assert_eq!(
                resource["_meta"]["ai.dinglebear.labby/subscribable"], said,
                "{resource}"
            );
        }
        let date = |listed: &Value, uri| {
            let changed = find(listed, uri)["annotations"]["lastModified"].clone();
            changed
                .as_str()
                .unwrap()
                .parse::<jiff::Timestamp>()
                .unwrap()
        };
        labby.fails("connection refused").await;
        let after = list().await;
        assert!(date(&after, STATUS) > date(&before, STATUS));
        assert!(date(&after, SERVERS) > date(&before, SERVERS));
        for uri in ["lab://gateway/limits", "lab://catalog"] {
            assert_eq!(date(&after, uri), date(&before, uri), "{uri}");
        }
        drop(labby.directory);
    }

    #[tokio::test]
    async fn a_session_on_stdio_follows_until_it_unsubscribes() {
        let labby = labby().await;
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let server = labby.server("stdio", McpRouteScope::Root);
        let serving = tokio::spawn(async move {
            server.serve(theirs).await.unwrap().waiting().await.unwrap();
        });
        let (reader, mut writer) = tokio::io::split(ours);
        let mut lines = tokio::io::BufReader::new(reader).lines();
        let mut send = async |message: Value| {
            writer
                .write_all(format!("{message}\n").as_bytes())
                .await
                .unwrap();
        };
        send(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "fixture", "version": "1"},
            }}),
        )
        .await;
        assert!(
            lines
                .next_line()
                .await
                .unwrap()
                .unwrap()
                .contains("\"subscribe\":true")
        );
        send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
        // The session is registered on that notice, which has no answer.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut said = async |time: Duration| {
            let until = Instant::now() + time;
            let mut said = String::new();
            while let Ok(Ok(Some(line))) = tokio::time::timeout_at(until, lines.next_line()).await {
                said.push_str(&line);
            }
            said
        };
        send(
            json!({"jsonrpc": "2.0", "id": 2, "method": "resources/subscribe",
            "params": {"uri": "lab://catalog"}}),
        )
        .await;
        let told = said(SOON).await;
        assert!(
            told.contains("`lab://catalog` cannot be followed: it does not change"),
            "{told}"
        );

        send(
            json!({"jsonrpc": "2.0", "id": 3, "method": "resources/subscribe",
            "params": {"uri": STATUS}}),
        )
        .await;
        assert_eq!(said(SOON).await.matches(UPDATED).count(), 1);
        labby.fails("connection refused").await;
        let told = said(SOON).await;
        assert!(told.contains(UPDATED) && told.contains(STATUS), "{told}");

        send(
            json!({"jsonrpc": "2.0", "id": 4, "method": "resources/unsubscribe",
            "params": {"uri": STATUS}}),
        )
        .await;
        labby.fails("connection reset").await;
        assert!(!said(PAUSE * 2).await.contains(UPDATED));
        serving.abort();
    }
}
