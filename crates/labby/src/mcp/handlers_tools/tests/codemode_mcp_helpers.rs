//! Resource templates, suggested values and events from a real Code Mode
//! script, against a real upstream over HTTP.
use super::*;
use crate::dispatch::agent_events::AgentEvents;
use crate::dispatch::codemode_notices::{NoticeLevel, NoticeProducer, NoticeStore, PublishNotice};
use crate::mcp::route_scope::McpRouteScope;
use rmcp::model::{
    CompleteRequestParams, CompleteResult, CompletionInfo, CustomNotification, CustomRequest,
    CustomResult, ErrorCode, ExtensionCapabilities, GetMeta as _, ListResourceTemplatesResult,
    ListResourcesResult, ResourceTemplate, ServerNotification,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde_json::{Value, json};

/// Lists one template, suggests values for it, has one event that is polled
/// and one that is only pushed.
#[derive(Clone, Default)]
struct Fixture {
    polls: Arc<AtomicUsize>,
    /// Reads of `hangs` and `rare`.
    others: Arc<AtomicUsize>,
    stopped: Arc<AtomicUsize>,
    /// Fails to list its events.
    broken: bool,
}

impl ServerHandler for Fixture {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        let mut capabilities = rmcp::model::ServerCapabilities::builder()
            .enable_resources()
            .enable_completions()
            .build();
        let mut extensions = ExtensionCapabilities::new();
        extensions.insert(
            "io.modelcontextprotocol/events".to_owned(),
            serde_json::Map::new(),
        );
        capabilities.extensions = Some(extensions);
        rmcp::model::ServerConfig::new(capabilities)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::default())
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult::with_all_items(vec![
            ResourceTemplate::new("repo://{owner}/{name}", "repo"),
            ResourceTemplate::new("ui://lab/{page}", "forged"),
        ]))
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, ErrorData> {
        let owner = request
            .context
            .as_ref()
            .and_then(|context| context.get_argument("owner"))
            .cloned()
            .unwrap_or_default();
        Ok(CompleteResult::new(
            CompletionInfo::with_all_values(vec![format!(
                "{} {owner}/{}labby",
                request.r#ref.as_resource_uri().unwrap_or_default(),
                request.argument.value
            )])
            .unwrap(),
        ))
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let params = request.params.unwrap_or_default();
        let quiet = |cursor: Value, next: u64| {
            Ok(CustomResult(json!({
                "events": [], "truncated": false, "hasMore": false,
                "cursor": cursor, "nextPollMs": next,
            })))
        };
        match (request.method.as_str(), params["name"].as_str()) {
            ("events/list", _) if self.broken => {
                Err(ErrorData::internal_error("no list today", None))
            }
            ("events/poll", Some("odd")) => Ok(CustomResult(json!("not an object"))),
            ("events/poll", Some("stuck")) => {
                context.ct.cancelled().await;
                quiet(Value::Null, 1)
            }
            ("events/stream", Some("ends")) => {
                let error = json!({"code": -32_603, "message": "restarting"});
                let params = json!({ "error": error });
                let mut ended =
                    CustomNotification::new("notifications/events/terminated", Some(params));
                ended.get_meta_mut().set_subscription_id(context.id.clone());
                let ended = ServerNotification::CustomNotification(ended);
                drop(context.peer.send_notification(ended).await);
                Ok(CustomResult(json!({"resultType": "complete"})))
            }
            ("events/poll", Some("live" | "gaps" | "ends")) => quiet(Value::Null, 1),
            ("events/poll", Some("rare")) => {
                if self.others.fetch_add(1, Ordering::SeqCst) > 0 {
                    return Err(ErrorData::new(ErrorCode(-32_025), "too soon", None));
                }
                quiet(json!("r1"), 60_000)
            }
            ("events/poll", Some("hangs")) => {
                if params["cursor"] == "h1" {
                    context.ct.cancelled().await;
                }
                quiet(json!("h1"), 1)
            }
            ("events/list", _) => Ok(CustomResult(json!({"events": [
                {"name": "build", "delivery": ["poll", "webhook"]},
                {"name": "alarm", "delivery": ["push"]},
            ]}))),
            ("events/poll", Some("build")) => {
                // The third read is the first to find something.
                let found = self.polls.fetch_add(1, Ordering::SeqCst) >= 2;
                let events = if found {
                    json!([{"name": "build", "eventId": "b1", "data": {"ok": true}}])
                } else {
                    json!([])
                };
                Ok(CustomResult(json!({
                    "resultType": "complete", "events": events, "truncated": false,
                    "cursor": format!("after {}", params["cursor"]), "hasMore": false,
                    "nextPollMs": 1,
                })))
            }
            ("events/stream", Some("alarm" | "live")) => {
                let send = |method: &'static str, params: Value| {
                    let mut notification = CustomNotification::new(method, Some(params));
                    notification
                        .get_meta_mut()
                        .set_subscription_id(context.id.clone());
                    context
                        .peer
                        .send_notification(ServerNotification::CustomNotification(notification))
                };
                let active = json!({"cursor": params["cursor"], "truncated": false});
                drop(send("notifications/events/active", active).await);
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                for (id, cursor) in [("a1", "c1"), ("a2", "c2"), ("a3", "c3")] {
                    let event = json!({"name": params["name"], "eventId": id, "cursor": cursor});
                    drop(send("notifications/events/event", event).await);
                }
                context.ct.cancelled().await;
                self.stopped.fetch_add(1, Ordering::SeqCst);
                Ok(CustomResult(json!({"resultType": "complete"})))
            }
            (_, Some("alarm" | "gaps")) => Err(ErrorData::new(
                ErrorCode(-32_026),
                "Unsupported",
                Some(json!({"feature": "deliveryMode", "value": "poll"})),
            )),
            _ => Err(ErrorData::new(ErrorCode(-32_023), "event not found", None)),
        }
    }
}

/// Run CODE as a caller with SCOPE, next to the fixture upstream `ci`. The
/// caller gets a notification of its own three seconds later. Returns what the
/// script returned and the fixture.
async fn run(code: &str, scope: &str, store: NoticeStore) -> (Value, Fixture) {
    run_on(code, scope, store, true).await
}

/// [`run`] on a daemon whose events are running only if EVENTS says so.
async fn run_on(code: &str, scope: &str, store: NoticeStore, events: bool) -> (Value, Fixture) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let fixture = Fixture::default();
    let service = |handler: Fixture| {
        StreamableHttpService::new(
            move || Ok(handler.clone()),
            Arc::new(NeverSessionManager::default()),
            StreamableHttpServerConfig::default().with_allowed_hosts(vec![address.to_string()]),
        )
    };
    let router = axum::Router::new()
        .nest_service("/mcp", service(fixture.clone()))
        .nest_service(
            "/broken",
            service(Fixture {
                broken: true,
                ..Fixture::default()
            }),
        );
    let upstream_task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let mut upstream = fixture_upstream_config("ci");
    upstream.url = Some(format!("http://{address}/mcp"));
    upstream.share_with_members = true;
    let mut private = fixture_upstream_config("private");
    // A key in the URL: Labby's own access, which is not shared with members.
    private.url = Some(format!("http://{address}/mcp?key=fixture"));
    let mut broken = fixture_upstream_config("broken");
    broken.url = Some(format!("http://{address}/broken"));
    broken.share_with_members = true;
    let upstreams = vec![upstream, private, broken];
    let pool = UpstreamPool::new();
    pool.seed_lazy_upstreams(&upstreams).await;
    let manager = code_mode_manager_with_test_runner(true, upstreams, Some(Arc::new(pool))).await;
    let mut server = test_server(
        crate::registry::build_default_registry(),
        Some(manager),
        McpRouteScope::Root,
    );
    server.transport_label = "http";
    let mut route_runtime = crate::mcp::runtime::McpRouteRuntime::default();
    route_runtime.agent_events =
        events.then(|| Arc::new(AgentEvents::without_webhooks_for_tests(store.clone())));
    server.route_runtime = Arc::new(route_runtime);
    let (transport, _client) = tokio::io::duplex(256 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let mut context = durable_scoped_context(running.peer().clone(), &[scope]);
    let parts = context
        .extensions
        .get_mut::<axum::http::request::Parts>()
        .unwrap();
    parts
        .extensions
        .get_mut::<labby_auth::auth_context::AuthContext>()
        .unwrap()
        .via_session = false;
    // What a 2026-07-28 client sends with its `tools/call`.
    parts
        .headers
        .insert("mcp-name", "codemode".parse().unwrap());
    let recipient =
        crate::mcp::notice_identity::notice_recipient(running.service(), &context).unwrap();
    let inbox = store.register(recipient).await.unwrap();
    let publish = tokio::spawn(async move {
        // Long enough for the script to be waiting already.
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        let notice = PublishNotice {
            inbox_id: inbox.id,
            source: "ci".into(),
            level: NoticeLevel::Info,
            message: "Deployed".into(),
            dedupe_key: "one".into(),
            ttl_seconds: 3600,
        };
        let producer = NoticeProducer {
            actor: "fixture".into(),
            admin: true,
        };
        store.publish(producer, notice).await
    });
    // A member's route, as a request without `lab:admin` gets it.
    let server = running.service().for_caller(&context.extensions).await;
    let result = Box::pin(
        server.call_tool_impl(
            CallToolRequestParams::new(CODE_MODE_TOOL_NAME)
                .with_arguments(json!({ "code": code }).as_object().unwrap().clone()),
            context,
        ),
    )
    .await
    .unwrap();
    upstream_task.abort();
    publish.abort();
    let structured = result.structured_content.clone().unwrap_or_default();
    assert_ne!(result.is_error, Some(true), "{structured}");
    (structured["result"].clone(), fixture)
}

/// Ends with what a failing call was refused with.
const KIND: &str = "const kind = (call) => call.then(() => 'answered', (error) => JSON.parse(error.message).kind);";

#[tokio::test]
async fn a_script_lists_templates_and_asks_for_values() {
    let (answer, _) = run(
        &format!(
            "async () => {{ {KIND}
                const listed = await codemode.listResourceTemplates('ci');
                const target = listed.resourceTemplates[0].uriTemplate;
                const own = await codemode.listResourceTemplates('labby');
                return {{
                    listed, own,
                    values: await codemode.complete(target, {{
                        argument: 'name', value: 'my-', arguments: {{ owner: 'jo' }},
                    }}),
                    names: await codemode.complete('lab://gateway/{{name}}/schema',
                        {{ argument: 'name', value: 'p' }}),
                    ui: await kind(codemode.complete('ui://x/{{y}}', {{ argument: 'y' }})),
                    unknown: await kind(codemode.listResourceTemplates('nope')),
                }};
            }}"
        ),
        "lab:admin",
        NoticeStore::memory().unwrap(),
    )
    .await;
    assert_eq!(
        answer["listed"]["resourceTemplates"],
        json!([{"uriTemplate": "lab://upstream/ci/repo://{owner}/{name}", "name": "ci/repo"}]),
        "the forged Labby page is left out"
    );
    assert_eq!(
        answer["values"]["values"],
        json!(["repo://{owner}/{name} jo/my-labby"])
    );
    let own: Vec<_> = answer["own"]["resourceTemplates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|template| &template["uriTemplate"])
        .collect();
    assert_eq!(
        own,
        ["stash://me/files/{file_id}", "lab://gateway/{name}/schema"]
    );
    assert_eq!(answer["names"]["values"], json!(["private"]));
    assert_eq!(answer["ui"], "invalid_param");
    assert_eq!(answer["unknown"], "not_found");
}

#[tokio::test]
async fn a_script_waits_for_polled_and_pushed_events() {
    let (answer, fixture) = run(
        &format!(
            "async () => {{ {KIND}
                const listed = await codemode.listEvents('ci');
                return {{
                    listed,
                    polled: await codemode.pollEvents('ci/build', {{ cursor: 'start', waitMs: 10000 }}),
                    pushed: await codemode.pollEvents('ci/alarm', {{ maxEvents: 2, waitMs: 10000 }}),
                    atOnce: await kind(codemode.pollEvents('ci/alarm')),
                    missing: await kind(codemode.pollEvents('ci/nothing', {{ waitMs: 50 }})),
                }};
            }}"
        ),
        "lab",
        NoticeStore::memory().unwrap(),
    )
    .await;
    assert_eq!(
        answer["listed"]["events"],
        json!([
            {"name": "ci/build", "delivery": ["poll"]},
            {"name": "ci/alarm", "delivery": ["push"]},
        ])
    );
    let polled = &answer["polled"];
    assert_eq!(polled["events"][0]["name"], "ci/build", "{polled}");
    assert_eq!(
        polled["cursor"], "after \"after \\\"after \\\\\\\"start\\\\\\\"\\\"\"",
        "each read goes on from the cursor of the last"
    );
    assert_eq!(fixture.polls.load(Ordering::SeqCst), 3);
    assert_eq!(
        answer["pushed"],
        json!({
            "events": [
                {"name": "ci/alarm", "eventId": "a1", "cursor": "c1"},
                {"name": "ci/alarm", "eventId": "a2", "cursor": "c2"},
            ],
            "cursor": "c2", "truncated": false, "hasMore": true,
        })
    );
    assert_eq!(
        fixture.stopped.load(Ordering::SeqCst),
        1,
        "a finished batch stops the server's stream"
    );
    assert_eq!(answer["atOnce"], "invalid_param");
    assert_eq!(answer["missing"], "not_found");
}

#[tokio::test]
async fn a_script_reads_labbys_own_events_and_only_in_its_scope() {
    let store = NoticeStore::memory().unwrap();
    let (answer, _) = run(
        &format!(
            "async () => {{ {KIND}
                const all = (await codemode.listEvents()).events.map((event) => event.name);
                return {{
                    all,
                    own: (await codemode.listEvents('labby')).events.map((event) => event.name),
                    waited: await codemode.pollEvents('labby.notification.created', {{ waitMs: 15000 }}),
                    hidden: await kind(codemode.listEvents('private')),
                    hiddenPoll: await kind(codemode.pollEvents('private/build')),
                }};
            }}"
        ),
        "lab",
        store,
    )
    .await;
    let own = [
        "labby.notification.created",
        "labby.server.down",
        "labby.server.up",
        "labby.sign_in.expired",
        "labby.run.finished",
    ];
    assert_eq!(answer["own"], json!(own));
    assert_eq!(
        answer["all"],
        json!([own.as_slice(), &["ci/build", "ci/alarm"]].concat()),
        "a list never shows a server kept for admins, and leaves out one that fails"
    );
    assert_eq!(
        answer["waited"]["events"][0]["data"]["message"], "Deployed",
        "{answer}"
    );
    assert_eq!(answer["hidden"], "forbidden");
    assert_eq!(answer["hiddenPoll"], "forbidden");
}

#[tokio::test]
async fn a_wait_survives_what_a_server_may_answer() {
    let (answer, fixture) = run(
        &format!(
            "async () => {{ {KIND}
                const timed = async (name) => {{
                    const start = Date.now();
                    const read = await codemode.pollEvents(name, {{ waitMs: 1500 }});
                    return {{ read, ms: Date.now() - start }};
                }};
                return {{
                    odd: await kind(codemode.pollEvents('ci/odd', {{ waitMs: 5000 }})),
                    oddAtOnce: await kind(codemode.pollEvents('ci/odd')),
                    live: await codemode.pollEvents('ci/live', {{ waitMs: 10000 }}),
                    gaps: await kind(codemode.pollEvents('ci/gaps', {{ waitMs: 5000 }})),
                    gapsAtOnce: await codemode.pollEvents('ci/gaps'),
                    ends: await codemode.pollEvents('ci/ends', {{ waitMs: 5000 }})
                        .catch((error) => error.message),
                    stuck: await kind(codemode.pollEvents('ci/stuck', {{ waitMs: 500 }})),
                    rare: await timed('ci/rare'),
                    hangs: await timed('ci/hangs'),
                    broken: await kind(codemode.listEvents('broken')),
                }};
            }}"
        ),
        "lab",
        NoticeStore::memory().unwrap(),
    )
    .await;
    assert_eq!(answer["odd"], "upstream_error", "{answer}");
    assert_eq!(answer["oddAtOnce"], "upstream_error");
    assert_eq!(
        answer["live"]["events"].as_array().unwrap().len(),
        3,
        "without a cursor to go on from, the wait uses the stream: {answer}"
    );
    assert_eq!(answer["gaps"], "invalid_param", "nothing can be missed");
    assert_eq!(answer["gapsAtOnce"]["cursor"], Value::Null);
    let ends = answer["ends"].as_str().unwrap();
    assert!(
        ends.contains("restarting"),
        "the stream's own error: {ends}"
    );
    assert_eq!(answer["stuck"], "timeout");
    assert_eq!(
        answer["rare"]["read"],
        json!({"events": [], "cursor": "r1", "truncated": false, "hasMore": false})
    );
    assert!(answer["rare"]["ms"].as_u64().unwrap() >= 1400, "{answer}");
    assert_eq!(
        fixture.others.load(Ordering::SeqCst),
        2,
        "read once more when the wait ends, which the server may refuse"
    );
    assert_eq!(answer["hangs"]["read"]["cursor"], "h1");
    assert!(answer["hangs"]["ms"].as_u64().unwrap() < 8000, "{answer}");
    assert_eq!(answer["broken"], "upstream_error");
}

#[tokio::test]
async fn a_daemon_without_events_offers_none_to_a_script() {
    let (answer, _) = run_on(
        &format!(
            "async () => {{ {KIND}
                return {{
                    all: await kind(codemode.listEvents()),
                    named: await kind(codemode.listEvents('ci')),
                    pushed: await kind(codemode.pollEvents('ci/alarm', {{ waitMs: 2000 }})),
                }};
            }}"
        ),
        "lab",
        NoticeStore::memory().unwrap(),
        false,
    )
    .await;
    assert_eq!(
        answer,
        json!({"all": "forbidden", "named": "forbidden", "pushed": "forbidden"})
    );
}
