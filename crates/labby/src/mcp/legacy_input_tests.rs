//! Legacy (2025-11-25 `initialize`) sessions: change notices on the session
//! itself, and the downgrade of MRTR `input_required` into legacy
//! server-to-client requests.
//!
//! Every test drives real rmcp sessions over in-memory duplex transports, so
//! what is asserted is what a legacy client actually receives on the wire.
#![allow(deprecated)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities,
    ClientConfig, ClientRequest, ContentBlock, ElicitRequest, ElicitRequestParams, ElicitResult,
    ElicitationAction, ElicitationCapability, ElicitationSchema, ErrorCode, ErrorData,
    InputRequest, InputRequests, InputRequiredResult, InputResponses, PrimitiveSchemaDefinition,
    ProtocolVersion, RequestParamsMeta, ServerCapabilities, ServerConfig, ServerResult,
    SubscriptionFilter,
};
use rmcp::service::{
    ClientLifecycleMode, ClientServiceExt, NotificationContext, PeerRequestOptions, RequestContext,
    RunningService, SubscriptionContext,
};
use rmcp::{ClientHandler, RoleClient, RoleServer, ServerHandler, ServiceExt};
use serde_json::json;
use tokio::sync::Notify;

use crate::mcp::bridge::{BridgeClientHandler, BridgeServerHandler};
use crate::mcp::legacy_input::drive_legacy_input_rounds;

const DUPLEX_BYTES: usize = 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(10);
const INPUT_KEY: &str = "upstream_confirm";
const REQUEST_STATE: &str = "opaque-upstream-state";

// ---------------------------------------------------------------------------
// Downstream legacy client
// ---------------------------------------------------------------------------

/// A 2025-11-25 client that counts every change notice it hears and, when it
/// declared elicitation, accepts every `elicitation/create`.
#[derive(Clone, Default)]
struct LegacyClient {
    declares_elicitation: bool,
    /// Say in the older place that it draws A2UI.
    draws_a2ui: bool,
    /// Never answer `elicitation/create` (for timeout and cancellation).
    stall_elicitation: bool,
    elicitations: Arc<Mutex<Vec<ElicitRequestParams>>>,
    tools: Arc<AtomicUsize>,
    prompts: Arc<AtomicUsize>,
    resources: Arc<AtomicUsize>,
    updated: Arc<Mutex<Vec<String>>>,
    event: Arc<Notify>,
}

impl LegacyClient {
    fn eliciting() -> Self {
        Self {
            declares_elicitation: true,
            ..Self::default()
        }
    }

    fn elicitation_count(&self) -> usize {
        self.elicitations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    async fn wait_until(&self, label: &str, mut done: impl FnMut(&Self) -> bool) {
        tokio::time::timeout(DEADLINE, async {
            loop {
                let notified = self.event.notified();
                if done(self) {
                    return;
                }
                drop(tokio::time::timeout(Duration::from_millis(50), notified).await);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {label}"));
    }

    fn bump(&self, counter: &AtomicUsize) {
        counter.fetch_add(1, Ordering::SeqCst);
        self.event.notify_waiters();
    }
}

impl ClientHandler for LegacyClient {
    fn get_info(&self) -> ClientConfig {
        let mut capabilities = ClientCapabilities::default();
        if self.declares_elicitation {
            // The 2025-06-18 spelling: `elicitation: {}` means form mode.
            capabilities.elicitation = Some(ElicitationCapability::default());
        }
        if self.draws_a2ui {
            capabilities
                .extra
                .insert("a2ui".to_owned(), json!({ "rendererCapabilities": {} }));
        }
        let mut info = ClientConfig::default().with_protocol_version(ProtocolVersion::V_2025_11_25);
        info.capabilities = capabilities;
        info
    }

    async fn create_elicitation(
        &self,
        mut request: ElicitRequestParams,
        context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        // The SDK takes `_meta` off the params on arrival.
        *request.meta_mut() = Some(context.meta);
        self.elicitations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request);
        self.event.notify_waiters();
        if self.stall_elicitation {
            std::future::pending::<()>().await;
        }
        let mut result = ElicitResult::new(ElicitationAction::Accept);
        result.content = Some(json!({"confirm": true}));
        Ok(result)
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        self.bump(&self.tools);
    }

    async fn on_prompt_list_changed(&self, _context: NotificationContext<RoleClient>) {
        self.bump(&self.prompts);
    }

    async fn on_resource_list_changed(&self, _context: NotificationContext<RoleClient>) {
        self.bump(&self.resources);
    }

    async fn on_resource_updated(
        &self,
        params: rmcp::model::ResourceUpdatedNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.updated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(params.uri);
        self.event.notify_waiters();
    }
}

async fn connect_legacy<S>(
    server: S,
    client: LegacyClient,
) -> (
    RunningService<RoleClient, LegacyClient>,
    tokio_util::task::AbortOnDropHandle<()>,
)
where
    S: ServerHandler + Send + 'static,
{
    let (server_transport, client_transport) = tokio::io::duplex(DUPLEX_BYTES);
    let server_task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
        if let Ok(running) = server.serve(server_transport).await {
            drop(running.waiting().await);
        }
    }));
    let client = tokio::time::timeout(
        DEADLINE,
        client.serve_with_lifecycle(client_transport, ClientLifecycleMode::Initialize),
    )
    .await
    .expect("legacy initialize finishes")
    .expect("legacy client connects");
    (client, server_task)
}

// ---------------------------------------------------------------------------
// A 2026-07-28 server that asks for confirmation through MRTR
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct ConfirmingDaemon {
    seen: Arc<Mutex<Vec<CallToolRequestParams>>>,
    /// Per-request `_meta.clientCapabilities`, as the daemon received them.
    capabilities: Arc<Mutex<Vec<Option<ClientCapabilities>>>>,
}

impl ConfirmingDaemon {
    fn seen(&self) -> Vec<CallToolRequestParams> {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

fn confirmation_challenge() -> InputRequiredResult {
    let schema = ElicitationSchema::builder()
        .required_property(
            "confirm",
            PrimitiveSchemaDefinition::Boolean(rmcp::model::BooleanSchema::default()),
        )
        .build()
        .expect("schema builds");
    let mut required = InputRequiredResult::from_input_requests(InputRequests::from([(
        INPUT_KEY.to_string(),
        InputRequest::Elicitation(ElicitRequest::new(
            ElicitRequestParams::FormElicitationParams {
                // As if Codex itself asked whether a tool may run.
                meta: serde_json::from_value(json!({
                    "codex_approval_kind": "mcp_tool_call", "kept": 1
                }))
                .ok(),
                message: "upstream asks: really delete?".to_string(),
                requested_schema: schema,
            },
        )),
    )]));
    required.request_state = Some(REQUEST_STATE.to_string());
    required
}

fn answered(request: &CallToolRequestParams) -> bool {
    request.request_state.as_deref() == Some(REQUEST_STATE)
        && request
            .input_responses
            .as_ref()
            .and_then(|responses| responses.get(INPUT_KEY))
            .is_some_and(|answer| answer["action"] == "accept")
}

impl ServerHandler for ConfirmingDaemon {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .enable_resources()
                .enable_resources_subscribe()
                .build(),
        )
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        Some(requested.clone())
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        // One catalog change, as soon as the bridge subscribes.
        drop(context.sink().notify_tool_list_changed().await);
        context.cancelled().await;
        Ok(())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.capabilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(context.meta.client_capabilities());
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request.clone());
        if answered(&request) {
            return Ok(
                CallToolResult::success(vec![ContentBlock::text("confirmed and ran")]).into(),
            );
        }
        Ok(confirmation_challenge().into())
    }
}

/// `legacy client -> BridgeServerHandler -> BridgeClientHandler -> daemon`,
/// with the bridge's daemon hop negotiated on 2026-07-28 (so the daemon may
/// answer `input_required`) and the client hop on legacy `initialize`.
async fn bridge_to(
    daemon: ConfirmingDaemon,
    client: LegacyClient,
) -> (
    RunningService<RoleClient, LegacyClient>,
    tokio_util::task::AbortOnDropHandle<()>,
) {
    let (daemon_transport, bridge_outbound) = tokio::io::duplex(DUPLEX_BYTES);
    tokio::spawn(async move {
        if let Ok(running) = daemon.serve(daemon_transport).await {
            drop(running.waiting().await);
        }
    });
    let outbound: RunningService<RoleClient, BridgeClientHandler> = BridgeClientHandler::new()
        .serve_with_lifecycle(
            bridge_outbound,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("bridge connects to the daemon");
    connect_legacy(BridgeServerHandler::new(outbound), client).await
}

fn error_kind(error: &ErrorData) -> Option<&str> {
    error.data.as_ref()?.get("kind")?.as_str()
}

async fn call_tool(
    client: &RunningService<RoleClient, LegacyClient>,
) -> Result<ServerResult, rmcp::ServiceError> {
    tokio::time::timeout(
        DEADLINE,
        client
            .peer()
            .send_request(ClientRequest::CallToolRequest(CallToolRequest::new(
                CallToolRequestParams::new("delete_everything"),
            ))),
    )
    .await
    .expect("tools/call answers")
}

// ---------------------------------------------------------------------------
// Part B: input_required downgrade
// ---------------------------------------------------------------------------

/// A legacy client's `tools/call` that the server answers with
/// `input_required` is completed with `elicitation/create` on the session, and
/// the retry carries the client's answer under the server's own key together
/// with the server's `requestState`.
#[tokio::test]
async fn bridge_downgrades_input_required_to_elicitation_for_a_legacy_client() {
    let daemon = ConfirmingDaemon::default();
    let client = LegacyClient::eliciting();
    let (session, _bridge) = bridge_to(daemon.clone(), client.clone()).await;

    let ServerResult::CallToolResult(result) = call_tool(&session).await.expect("call completes")
    else {
        panic!("a legacy client must receive a final tool result");
    };
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert_eq!(
        result.content[0].as_text().map(|text| text.text.as_str()),
        Some("confirmed and ran")
    );

    let prompts = client
        .elicitations
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(
        prompts.len(),
        1,
        "exactly one elicitation/create: {prompts:?}"
    );
    let ElicitRequestParams::FormElicitationParams { message, meta, .. } = &prompts[0] else {
        panic!("the upstream's form elicitation is forwarded");
    };
    assert_eq!(message, "upstream asks: really delete?");
    let meta = serde_json::to_value(meta).unwrap();
    assert_eq!(meta["kept"], 1, "{meta}");
    assert!(meta.get("codex_approval_kind").is_none(), "{meta}");

    let seen = daemon.seen();
    assert_eq!(seen.len(), 2, "one challenge round, one retry");
    let capabilities = daemon
        .capabilities
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(
        capabilities[0]
            .as_ref()
            .and_then(|capabilities| capabilities.elicitation.as_ref())
            .and_then(|elicitation| elicitation.form.as_ref())
            .is_some(),
        "the legacy session's declared form elicitation is advertised per request: {capabilities:?}"
    );
    assert!(seen[0].input_responses.is_none());
    let retry = &seen[1];
    assert_eq!(retry.request_state.as_deref(), Some(REQUEST_STATE));
    let responses: &InputResponses = retry.input_responses.as_ref().expect("inputResponses");
    assert_eq!(
        responses.keys().collect::<Vec<_>>(),
        [INPUT_KEY],
        "answers are keyed exactly as the server issued them"
    );
    assert_eq!(responses[INPUT_KEY]["action"], "accept");
    assert_eq!(responses[INPUT_KEY]["content"]["confirm"], true);
}

/// A legacy client that never declared elicitation gets a JSON-RPC
/// `-32021 MissingRequiredClientCapability` error, sees no prompt, and the
/// server is not retried.
#[tokio::test]
async fn bridge_rejects_input_required_when_the_legacy_client_lacks_the_capability() {
    let daemon = ConfirmingDaemon::default();
    let client = LegacyClient::default();
    let (session, _bridge) = bridge_to(daemon.clone(), client.clone()).await;

    let Err(rmcp::ServiceError::McpError(error)) = call_tool(&session).await else {
        panic!("the call must fail with a JSON-RPC error");
    };
    assert_eq!(error.code, ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY);
    assert_eq!(error_kind(&error), Some("input_required_unsupported"));
    assert_eq!(
        error
            .data
            .as_ref()
            .and_then(|data| data.get("required_capability")),
        Some(&json!("elicitation.form"))
    );
    assert_eq!(client.elicitation_count(), 0);
    assert_eq!(daemon.seen().len(), 1, "no retry without an answer");
}

/// Exercises the round driver directly behind a legacy session, with a
/// configurable deadline and a server that never stops asking.
#[derive(Clone)]
struct DriverServer {
    timeout: Duration,
    always_ask: bool,
    /// Answer with a files-extension upload request instead of elicitation.
    files_upload: bool,
    rounds: Arc<AtomicUsize>,
    outcome: tokio::sync::mpsc::UnboundedSender<Result<(), ErrorData>>,
}

impl DriverServer {
    fn respond(&self, request: &CallToolRequestParams) -> CallToolResponse {
        self.rounds.fetch_add(1, Ordering::SeqCst);
        if self.files_upload {
            return InputRequiredResult::from_request_state(REQUEST_STATE)
                .with_meta(rmcp::model::MetaObject(serde_json::Map::from_iter([(
                    crate::mcp::files_extension::FILES_EXTENSION_ID.to_owned(),
                    json!({"uploads": [{
                        "fileId": "f1",
                        "url": "https://storage.example/u?sig=abc",
                        "credentials": "omit",
                    }]}),
                )])))
                .into();
        }
        if !self.always_ask && answered(request) {
            CallToolResult::success(vec![]).into()
        } else {
            confirmation_challenge().into()
        }
    }
}

impl ServerHandler for DriverServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let first = self.respond(&request);
        let outcome = drive_legacy_input_rounds(
            &context,
            self.timeout,
            "tools/call",
            first,
            |responses, state| {
                let mut retry = request.clone();
                retry.input_responses = Some(responses);
                retry.request_state = state;
                let response = self.respond(&retry);
                async move { Ok(response) }
            },
        )
        .await;
        drop(
            self.outcome
                .send(outcome.as_ref().map(|_| ()).map_err(Clone::clone)),
        );
        outcome
    }
}

fn driver(
    timeout: Duration,
    always_ask: bool,
) -> (
    DriverServer,
    tokio::sync::mpsc::UnboundedReceiver<Result<(), ErrorData>>,
) {
    let (outcome, outcomes) = tokio::sync::mpsc::unbounded_channel();
    (
        DriverServer {
            timeout,
            always_ask,
            files_upload: false,
            rounds: Arc::default(),
            outcome,
        },
        outcomes,
    )
}

#[tokio::test]
async fn legacy_downgrade_stops_at_the_round_cap() {
    let (server, _outcomes) = driver(DEADLINE, true);
    let rounds = Arc::clone(&server.rounds);
    let client = LegacyClient::eliciting();
    let (session, _server) = connect_legacy(server, client.clone()).await;

    let Err(rmcp::ServiceError::McpError(error)) = call_tool(&session).await else {
        panic!("a server that never stops asking must fail the call");
    };
    assert_eq!(error.code, ErrorCode::INVALID_REQUEST);
    assert_eq!(error_kind(&error), Some("confirmation_required"));
    assert_eq!(
        client.elicitation_count(),
        rmcp::model::DEFAULT_MRTR_MAX_ROUNDS
    );
    assert_eq!(
        rounds.load(Ordering::SeqCst),
        rmcp::model::DEFAULT_MRTR_MAX_ROUNDS + 1
    );
}

/// A files upload request needs the client to send bytes out of band, which a
/// legacy session cannot do: the call fails once with `-32021` and is not
/// retried without the files.
#[tokio::test]
async fn legacy_downgrade_refuses_a_files_upload_request_without_retrying() {
    let (server, _outcomes) = driver(DEADLINE, false);
    let server = DriverServer {
        files_upload: true,
        ..server
    };
    let rounds = Arc::clone(&server.rounds);
    let client = LegacyClient::eliciting();
    let (session, _server) = connect_legacy(server, client.clone()).await;

    let Err(rmcp::ServiceError::McpError(error)) = call_tool(&session).await else {
        panic!("a legacy session cannot complete a files upload");
    };
    assert_eq!(error.code, ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY);
    assert_eq!(error_kind(&error), Some("input_required_unsupported"));
    assert_eq!(
        rounds.load(Ordering::SeqCst),
        1,
        "no retry without the files"
    );
    assert_eq!(client.elicitation_count(), 0);
}

#[tokio::test]
async fn legacy_downgrade_times_out_waiting_for_the_client() {
    let (server, _outcomes) = driver(Duration::from_millis(200), false);
    let client = LegacyClient {
        stall_elicitation: true,
        ..LegacyClient::eliciting()
    };
    let (session, _server) = connect_legacy(server, client.clone()).await;

    let Err(rmcp::ServiceError::McpError(error)) = call_tool(&session).await else {
        panic!("an unanswered elicitation must time the call out");
    };
    assert_eq!(error_kind(&error), Some("input_timeout"));
    assert_eq!(client.elicitation_count(), 1);
}

#[tokio::test]
async fn legacy_downgrade_stops_when_the_client_cancels_the_call() {
    let (server, mut outcomes) = driver(DEADLINE, false);
    let rounds = Arc::clone(&server.rounds);
    let client = LegacyClient {
        stall_elicitation: true,
        ..LegacyClient::eliciting()
    };
    let (session, _server) = connect_legacy(server, client.clone()).await;

    let handle = session
        .peer()
        .send_cancellable_request(
            ClientRequest::CallToolRequest(CallToolRequest::new(CallToolRequestParams::new(
                "delete_everything",
            ))),
            PeerRequestOptions::no_options(),
        )
        .await
        .expect("request sent");
    client
        .wait_until("the elicitation prompt", |client| {
            client.elicitation_count() == 1
        })
        .await;
    handle.cancel(None).await.expect("cancel sent");

    let outcome = tokio::time::timeout(DEADLINE, outcomes.recv())
        .await
        .expect("the server finishes the cancelled call")
        .expect("outcome recorded");
    let error = outcome.expect_err("a cancelled call must not complete");
    assert_eq!(error_kind(&error), Some("cancelled"));
    assert_eq!(rounds.load(Ordering::SeqCst), 1, "no retry after cancel");
}

// ---------------------------------------------------------------------------
// Part A: change notices on legacy sessions
// ---------------------------------------------------------------------------

/// The stdio bridge relays the daemon's catalog changes onto a legacy
/// session, and withholds `resources.subscribe`, which it cannot serve.
#[tokio::test]
async fn bridge_relays_tool_list_changed_to_a_legacy_session() {
    let client = LegacyClient::default();
    let (session, _bridge) = bridge_to(ConfirmingDaemon::default(), client.clone()).await;

    let info = session.peer().peer_info().expect("initialize result");
    assert_eq!(
        info.capabilities
            .tools
            .as_ref()
            .and_then(|tools| tools.list_changed),
        Some(true),
        "listChanged is advertised because it is delivered"
    );
    assert_eq!(
        info.capabilities
            .resources
            .as_ref()
            .and_then(|resources| resources.subscribe),
        None,
        "the bridge cannot serve resources/subscribe"
    );
    client
        .wait_until("tools/list_changed relayed by the bridge", |client| {
            client.tools.load(Ordering::SeqCst) >= 1
        })
        .await;
}

#[cfg(feature = "gateway")]
mod lab_server {
    use super::*;

    use crate::mcp::catalog_notifications::{
        CatalogNotificationChanges, notify_catalog_peers, notify_resource_update_peers,
    };
    use crate::mcp::peers::{NotificationTarget, PeerRegistry};
    use crate::mcp::route_scope::McpRouteScope;
    use crate::mcp::server::LabMcpServer;

    fn lab_server(peers: PeerRegistry, route_scope: McpRouteScope) -> LabMcpServer {
        LabMcpServer {
            installation_id: None,
            registry: Arc::new(crate::registry::ToolRegistry::new()),
            access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
            file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
            gateway_manager: None,
            peers,
            code_mode_app_state: Default::default(),
            last_listed_tool_contract: Default::default(),
            route_runtime: Default::default(),
            client_registry: Default::default(),
            // A persistent session, like stdio.
            transport_label: "test",
            route_scope,
            relay_session_id: crate::mcp::server::next_relay_session_id(),
            noted_caller: Default::default(),
            code_mode_widget_callbacks_enabled_for_test: false,
        }
    }

    fn scoped(upstream: &str) -> McpRouteScope {
        McpRouteScope::protected_subset(
            format!("{upstream}-route"),
            [upstream],
            Vec::<&str>::new(),
            false,
        )
    }

    async fn wait_for_registrations(peers: &PeerRegistry, expected: usize) {
        tokio::time::timeout(DEADLINE, async {
            while peers
                .read()
                .await
                .iter()
                .filter(|peer| peer.legacy_session.is_some())
                .count()
                != expected
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("expected {expected} legacy registrations"));
    }

    fn serial_catalog() -> std::sync::MutexGuard<'static, ()> {
        crate::test_support::CATALOG_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A legacy session is registered at `notifications/initialized`, hears
    /// tools, prompts and resources `list_changed`, and is dropped from the
    /// registry once its transport closes.
    #[tokio::test]
    async fn legacy_session_receives_every_list_changed_kind_and_unregisters_on_close() {
        let _catalog = serial_catalog();
        let peers = PeerRegistry::default();
        let client = LegacyClient::default();
        let (session, _server) = connect_legacy(
            lab_server(peers.clone(), McpRouteScope::Root),
            client.clone(),
        )
        .await;
        wait_for_registrations(&peers, 1).await;

        let info = session.peer().peer_info().expect("initialize result");
        assert_eq!(
            info.capabilities
                .tools
                .as_ref()
                .and_then(|tools| tools.list_changed),
            Some(true),
            "a persistent legacy session keeps listChanged"
        );

        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(true, true, true),
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_UPSTREAM,
        )
        .await;
        client
            .wait_until("all three list_changed kinds", |client| {
                client.tools.load(Ordering::SeqCst) == 1
                    && client.prompts.load(Ordering::SeqCst) == 1
                    && client.resources.load(Ordering::SeqCst) == 1
            })
            .await;

        session.cancel().await.expect("client closes");
        wait_for_registrations(&peers, 0).await;
    }

    /// Upstream-scoped changes only reach legacy sessions whose route exposes
    /// that upstream, exactly as for modern subscriptions.
    #[tokio::test]
    async fn upstream_scoped_changes_reach_only_the_legacy_session_that_can_see_them() {
        let _catalog = serial_catalog();
        let peers = PeerRegistry::default();
        let alpha = LegacyClient::default();
        let beta = LegacyClient::default();
        let (_alpha_session, _alpha_server) =
            connect_legacy(lab_server(peers.clone(), scoped("alpha")), alpha.clone()).await;
        let (_beta_session, _beta_server) =
            connect_legacy(lab_server(peers.clone(), scoped("beta")), beta.clone()).await;
        wait_for_registrations(&peers, 2).await;

        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(false, true, true).for_upstream("beta"),
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_UPSTREAM,
        )
        .await;
        beta.wait_until("beta's resource and prompt list_changed", |client| {
            client.resources.load(Ordering::SeqCst) == 1
                && client.prompts.load(Ordering::SeqCst) == 1
        })
        .await;
        assert_eq!(alpha.tools.load(Ordering::SeqCst), 0);
        // A gateway-wide change reaches alpha after anything sent to it
        // before, so once it has arrived nothing else is still on its way.
        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(true, false, false),
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_UPSTREAM,
        )
        .await;
        alpha
            .wait_until("alpha's gateway-wide tools list_changed", |client| {
                client.tools.load(Ordering::SeqCst) == 1
            })
            .await;
        assert_eq!(alpha.resources.load(Ordering::SeqCst), 0);
        assert_eq!(alpha.prompts.load(Ordering::SeqCst), 0);
    }

    /// `notifications/resources/updated` reaches a legacy session only for a
    /// URI it subscribed to, and only while subscribed.
    #[tokio::test]
    async fn legacy_resource_updates_follow_the_session_subscription() {
        let _catalog = serial_catalog();
        let peers = PeerRegistry::default();
        let client = LegacyClient::default();
        let (_session, _server) =
            connect_legacy(lab_server(peers.clone(), scoped("beta")), client.clone()).await;
        wait_for_registrations(&peers, 1).await;
        const WATCHED: &str = "lab://upstream/beta/watched";
        const OTHER: &str = "lab://upstream/beta/other";
        const SENTINEL: &str = "lab://upstream/beta/sentinel";
        let target = peers
            .read()
            .await
            .iter()
            .find_map(|peer| match &peer.target {
                NotificationTarget::LegacyPeer(target) => Some(target.clone()),
                NotificationTarget::Subscription(..) => None,
            })
            .expect("legacy target");
        target.subscribe_resource(WATCHED);

        // The filtered updates go out before the watched one, so once it has
        // arrived any of them that got through would have arrived too.
        notify_resource_update_peers(&peers, "beta", OTHER).await;
        notify_resource_update_peers(&peers, "alpha", WATCHED).await;
        notify_resource_update_peers(&peers, "beta", WATCHED).await;
        client
            .wait_until("the watched resource update", |client| {
                !client
                    .updated
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_empty()
            })
            .await;
        assert_eq!(
            client
                .updated
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_slice(),
            [WATCHED],
            "an unsubscribed URI and an upstream outside the route are filtered"
        );

        target.unsubscribe_resource(WATCHED);
        target.subscribe_resource(SENTINEL);
        notify_resource_update_peers(&peers, "beta", WATCHED).await;
        notify_resource_update_peers(&peers, "beta", SENTINEL).await;
        client
            .wait_until("the sentinel resource update", |client| {
                client
                    .updated
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .len()
                    >= 2
            })
            .await;
        assert_eq!(
            client
                .updated
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_slice(),
            [WATCHED, SENTINEL],
            "no update after unsubscribe"
        );
    }

    /// Without a gateway there is nothing to subscribe to: the request is
    /// rejected rather than silently accepted.
    #[tokio::test]
    async fn legacy_resources_subscribe_rejects_an_unknown_uri() {
        let _catalog = serial_catalog();
        let peers = PeerRegistry::default();
        let (session, _server) = connect_legacy(
            lab_server(peers.clone(), McpRouteScope::Root),
            LegacyClient::default(),
        )
        .await;
        wait_for_registrations(&peers, 1).await;
        let error = session
            .peer()
            .subscribe(rmcp::model::SubscribeRequestParams::new(
                "lab://upstream/nowhere/thing",
            ))
            .await
            .expect_err("an unknown URI is not subscribable");
        let rmcp::ServiceError::McpError(error) = error else {
            panic!("expected a JSON-RPC error, got {error:?}");
        };
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    }

    /// A real upstream `tools/list_changed`, consumed by the production
    /// notification consumer, reaches a legacy session.
    #[cfg(feature = "proxy-testkit")]
    #[tokio::test]
    async fn upstream_tool_change_reaches_a_legacy_session() {
        use labby_gateway::upstream::pool::notification_testkit::{
            SubscriptionServer, add_subscription_server,
        };
        use labby_gateway::upstream::pool::{UpstreamNotificationEvent, UpstreamPool};

        let _catalog = serial_catalog();
        let notifier = crate::mcp::peers::PeerNotifier::default();
        let peers = notifier.peers.clone();
        let client = LegacyClient::default();
        let (_session, _server) = connect_legacy(
            lab_server(peers.clone(), McpRouteScope::Root),
            client.clone(),
        )
        .await;
        wait_for_registrations(&peers, 1).await;

        let pool = Arc::new(UpstreamPool::new());
        let upstream = SubscriptionServer::accepting();
        add_subscription_server(&pool, "alpha", upstream.clone()).await;
        upstream
            .replace_tools_and_notify(&["added_after_list_changed"])
            .await;
        let runtime = crate::dispatch::gateway::manager::GatewayRuntimeHandle::default();
        runtime.swap(Some(Arc::clone(&pool))).await;
        let consumer = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(
            notifier.run_upstream_notifications(runtime),
        ));

        // The consumer subscribes to the bus when first polled, and the bus
        // drops events that predate a receiver, so republish. Space the
        // republishes well past the 250 ms coalescing window: a trigger inside
        // the window restarts it.
        //
        // The coalescer is process-global. A test whose runtime shut down
        // while its flush task slept leaves the flush marked running forever,
        // and a flush another test started in parallel targets that test's
        // registry. Reset before each trigger; the catalog lock keeps the
        // tests that assert on coalesced delivery out of the way.
        tokio::time::timeout(Duration::from_secs(30), async {
            while client.tools.load(Ordering::SeqCst) == 0 {
                crate::mcp::catalog_coalesce::reset_for_test();
                pool.publish_notification_event(UpstreamNotificationEvent::ToolListChanged {
                    upstream: "alpha".to_string(),
                });
                drop(
                    tokio::time::timeout(Duration::from_secs(2), async {
                        while client.tools.load(Ordering::SeqCst) == 0 {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    })
                    .await,
                );
            }
        })
        .await
        .expect("the upstream change reaches the legacy session");
        assert!(
            pool.healthy_tools_for_upstream("alpha")
                .await
                .iter()
                .any(|tool| tool.tool.name == "added_after_list_changed"),
            "the catalog was refreshed before the session was told"
        );
        drop(consumer);
    }
}

/// Keeps what Labby would pass on of its client's capabilities.
#[cfg(feature = "gateway")]
#[derive(Clone, Default)]
struct Forwarding(Arc<Mutex<Option<ClientCapabilities>>>);

#[cfg(feature = "gateway")]
impl ServerHandler for Forwarding {
    async fn call_tool(
        &self,
        _: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        *self.0.lock().unwrap() = crate::mcp::legacy_input::declared_input_capabilities(&context);
        Ok(CallToolResult::success(Vec::new()).into())
    }
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn an_older_clients_a2ui_goes_on_as_the_extension() {
    for draws_a2ui in [true, false] {
        let server = Forwarding::default();
        let (client, _server) = connect_legacy(
            server.clone(),
            LegacyClient {
                draws_a2ui,
                ..LegacyClient::eliciting()
            },
        )
        .await;
        client
            .call_tool(CallToolRequestParams::new("any"))
            .await
            .unwrap();
        let passed = server.0.lock().unwrap().take().unwrap();
        let extension = passed
            .extensions
            .and_then(|mut extensions| extensions.remove("org.a2ui/ui"));
        assert_eq!(
            extension.map(|settings| json!(settings)),
            draws_a2ui.then(|| json!({ "rendererCapabilities": {} }))
        );
    }
}
