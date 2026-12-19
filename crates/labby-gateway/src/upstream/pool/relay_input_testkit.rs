//! Fixtures for a legacy (`initialize`) upstream that asks its client for
//! input during a relayed call (see `relay_input_tests`).

// Sampling and roots are SEP-2577-deprecated; these fixtures exercise them.
#![allow(deprecated)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, ClientConfig,
    ContentBlock, ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationSchema,
    ErrorData, InputRequest, InputRequiredResult, InputResponses, PrimitiveSchemaDefinition,
    ProtocolVersion, RequestId, ServerCapabilities, ServerConfig,
};
use rmcp::service::{RequestContext, RunningService, ServiceError};
use rmcp::{
    ClientHandler, ClientLifecycleMode, ClientServiceExt, RoleClient, RoleServer, ServerHandler,
    ServiceExt,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::helpers::IN_PROCESS_PEER_BUFFER_BYTES;
use super::legacy_client::VersionedClientHandler;
use super::lifecycle_compat::legacy_protocol_version;
use super::relay::{RelayClientHandler, RelayRouteState};
use super::relay_cache::{RelayCachedConnection, capability_fingerprint};
use super::{
    CapabilityCallError, TaskRouteAuthorization, UpstreamClientService, UpstreamConnection,
    UpstreamPool, relay_client_capabilities,
};
use crate::upstream::types::UpstreamRuntimeMetadata;
use labby_runtime::gateway_config::UpstreamConfig;

pub(super) const SESSION: u64 = 1;
pub(super) const WAIT: Duration = Duration::from_secs(5);

pub(super) fn elicitation_capabilities() -> ClientCapabilities {
    ClientCapabilities::builder().enable_elicitation().build()
}

pub(super) fn name_form(message: &str) -> ElicitRequestParams {
    ElicitRequestParams::FormElicitationParams {
        meta: None,
        message: message.to_string(),
        requested_schema: ElicitationSchema::builder()
            .required_property(
                "name",
                PrimitiveSchemaDefinition::String(rmcp::model::StringSchema::default()),
            )
            .build()
            .expect("schema builds"),
    }
}

pub(super) fn text_result(text: impl Into<String>) -> CallToolResponse {
    CallToolResult::success(vec![ContentBlock::text(text)]).into()
}

pub(super) fn answered_name(result: &ElicitResult) -> String {
    let name = result
        .content
        .as_ref()
        .and_then(|content| content.get("name"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("-");
    format!("{:?}:{name}", result.action).to_lowercase()
}

/// A legacy upstream that asks its client for input from inside `tools/call`.
#[derive(Clone, Default)]
pub(super) struct LegacyAskingUpstream {
    /// Upstream requests that saw `notifications/cancelled`.
    pub(super) cancelled: Arc<AtomicUsize>,
}

impl ServerHandler for LegacyAskingUpstream {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        match request.name.as_ref() {
            "ask_twice" => {
                let mut answers = Vec::new();
                for message in ["first name?", "second name?"] {
                    let answer = context
                        .peer
                        .create_elicitation(name_form(message))
                        .await
                        .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
                    answers.push(answered_name(&answer));
                }
                Ok(text_result(answers.join(",")))
            }
            "ask_then_wait" => {
                drop(context.peer.create_elicitation(name_form("name?")).await);
                context.ct.cancelled().await;
                self.cancelled.fetch_add(1, Ordering::SeqCst);
                Err(ErrorData::internal_error("cancelled", None))
            }
            "roots" => match context.peer.list_roots().await {
                Ok(roots) => Ok(text_result(format!("roots:{}", roots.roots.len()))),
                Err(ServiceError::McpError(error)) => {
                    Ok(text_result(format!("roots-error:{}", error.code.0)))
                }
                Err(error) => Ok(text_result(format!("roots-failure:{error}"))),
            },
            other => Err(ErrorData::invalid_params(
                format!("unknown tool {other}"),
                None,
            )),
        }
    }
}

/// The downstream server half Labby holds for one client session.
#[derive(Clone)]
pub(super) struct DownstreamServer;

impl ServerHandler for DownstreamServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

/// A 2026-07-28 client: it answers with MRTR retries, never callbacks.
#[derive(Clone)]
pub(super) struct ModernAgent;

impl ClientHandler for ModernAgent {
    fn get_info(&self) -> ClientConfig {
        let mut info = ClientConfig::default();
        info.capabilities = elicitation_capabilities();
        info
    }
}

/// A 2025-11-25 stdio-style client that answers `elicitation/create` itself.
#[derive(Clone, Default)]
pub(super) struct LegacyAgent {
    pub(super) elicitations: Arc<AtomicUsize>,
    pub(super) capabilities: ClientCapabilities,
}

impl ClientHandler for LegacyAgent {
    fn get_info(&self) -> ClientConfig {
        let mut info = ClientConfig::default();
        info.protocol_version = ProtocolVersion::V_2025_11_25;
        info.capabilities = self.capabilities.clone();
        info
    }

    async fn create_elicitation(
        &self,
        _request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let count = self.elicitations.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(ElicitResult::new(ElicitationAction::Accept)
            .with_content(json!({ "name": format!("legacy-{count}") })))
    }
}

pub(super) struct Fixture {
    pub(super) pool: UpstreamPool,
    pub(super) config: UpstreamConfig,
    pub(super) downstream: RunningService<RoleServer, DownstreamServer>,
    pub(super) capabilities: ClientCapabilities,
    pub(super) upstream: LegacyAskingUpstream,
}

pub(super) async fn legacy_relay_fixture<A: ClientHandler>(
    agent: A,
    agent_lifecycle: ClientLifecycleMode,
    capabilities: ClientCapabilities,
    relay_timeout: Duration,
) -> Fixture {
    let pool = UpstreamPool::new().with_relay_timeout(relay_timeout);
    let config = super::testsupport::resource_proxying_test_upstream_config();
    pool.register_upstream_config_for_tests(&config);

    let (gateway_transport, agent_transport) = tokio::io::duplex(IN_PROCESS_PEER_BUFFER_BYTES);
    tokio::spawn(async move {
        let running = agent
            .serve_with_lifecycle(agent_transport, agent_lifecycle)
            .await
            .expect("agent connects");
        // Activate the downstream server before the fixture keeps its peer.
        tokio::time::timeout(WAIT, running.peer().list_tools(None))
            .await
            .expect("agent activation finishes")
            .expect("agent activates the downstream server");
        drop(running.waiting().await);
    });
    let downstream = DownstreamServer
        .serve(gateway_transport)
        .await
        .expect("downstream server connects");

    let upstream = LegacyAskingUpstream::default();
    let (upstream_transport, relay_transport) = tokio::io::duplex(IN_PROCESS_PEER_BUFFER_BYTES);
    let upstream_server = upstream.clone();
    let upstream_task = tokio::spawn(async move {
        let running = upstream_server
            .serve(upstream_transport)
            .await
            .expect("legacy upstream connects");
        drop(running.waiting().await);
    });
    let capabilities = relay_client_capabilities(capabilities);
    let routes = Arc::new(RelayRouteState::default());
    let handler = RelayClientHandler::new_with_routes(
        downstream.peer().clone(),
        Arc::from(config.name.as_str()),
        capabilities.clone(),
        Arc::clone(&routes),
        pool.notification_tx.clone(),
        true,
    )
    .with_input_timeout(relay_timeout);
    let service = VersionedClientHandler::new(handler, legacy_protocol_version())
        .serve_with_lifecycle(relay_transport, ClientLifecycleMode::Initialize)
        .await
        .expect("legacy relay connection initializes");
    let peer = service.peer().clone();
    assert!(
        peer.peer_info()
            .is_some_and(|info| info.protocol_version < ProtocolVersion::V_2026_07_28),
        "the relay connection negotiated a legacy protocol"
    );
    pool.relay_connections.write().await.insert(
        (
            config.name.clone(),
            SESSION,
            None,
            capability_fingerprint(&capabilities),
        ),
        RelayCachedConnection {
            active_calls: Arc::new(()),
            _connection: UpstreamConnection::new_with_client_service(
                UpstreamClientService::Versioned(service),
                Some(upstream_task),
                peer.clone(),
                UpstreamRuntimeMetadata::default(),
            ),
            peer,
            capability_fingerprint: capability_fingerprint(&capabilities),
            routes,
            cancellation_sender: None,
            last_used: Instant::now(),
        },
    );
    Fixture {
        pool,
        config,
        downstream,
        capabilities,
        upstream,
    }
}

pub(super) async fn modern_fixture(relay_timeout: Duration) -> Fixture {
    legacy_relay_fixture(
        ModernAgent,
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
        elicitation_capabilities(),
        relay_timeout,
    )
    .await
}

impl Fixture {
    pub(super) async fn call(
        &self,
        params: CallToolRequestParams,
        cancel: CancellationToken,
    ) -> Result<CallToolResponse, CapabilityCallError> {
        tokio::time::timeout(
            WAIT,
            self.pool.call_tool_relayed(
                &self.config,
                None,
                params,
                self.downstream.peer().clone(),
                RequestId::String("downstream".into()),
                cancel,
                SESSION,
                self.capabilities.clone(),
                None,
                TaskRouteAuthorization::root(),
            ),
        )
        .await
        .expect("relayed call answers within the test deadline")
        .expect("cached relay connection exists")
    }
}

pub(super) fn expect_input_required(response: CallToolResponse) -> InputRequiredResult {
    match response {
        CallToolResponse::InputRequired(required) => required,
        other => panic!("expected input_required, got {other:?}"),
    }
}

pub(super) fn expect_text(response: CallToolResponse) -> String {
    match response {
        CallToolResponse::Complete(result) => result
            .content
            .first()
            .and_then(ContentBlock::as_text)
            .map(|text| text.text.clone())
            .expect("text result"),
        other => panic!("expected a complete result, got {other:?}"),
    }
}

/// The only pending request of an `input_required` result.
pub(super) fn only_request(required: &InputRequiredResult) -> (String, InputRequest) {
    let requests = required.input_requests.as_ref().expect("input requests");
    assert_eq!(requests.len(), 1, "one upstream question per round");
    let (key, request) = requests.iter().next().expect("one request");
    (key.clone(), request.clone())
}

pub(super) fn retry(
    name: &'static str,
    state: &str,
    key: &str,
    name_answer: &str,
) -> CallToolRequestParams {
    let mut params = CallToolRequestParams::new(name);
    params.request_state = Some(state.to_string());
    params.input_responses = Some(InputResponses::from([(
        key.to_string(),
        json!({ "action": "accept", "content": { "name": name_answer } }),
    )]));
    params
}

pub(super) fn error_reason(error: &CapabilityCallError) -> Option<String> {
    match error {
        CapabilityCallError::Mcp { data, .. } => data
            .data
            .as_ref()
            .and_then(|data| data.get("reason"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        _ => None,
    }
}
