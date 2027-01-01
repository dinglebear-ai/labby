//! `BridgeServerHandler` — a `ServerHandler` that is itself an MCP client of
//! the real, canonical `labby serve` daemon.
//!
//! Every data-plane request this handler receives over its own transport
//! (stdio, in practice -- see `cli/serve.rs`) is forwarded verbatim to the
//! live daemon via `crate::live_gateway`, and the daemon's response is
//! returned as-is. This process builds no `GatewayManager`, no upstream
//! pool, and no local OAuth state of its own -- it's a thin pipe, not a
//! second independent gateway instance. That's what keeps a locally
//! stdio-spawned `labby` from silently diverging from the one true running
//! daemon: config, upstream connections, and OAuth refresh state all live in
//! exactly one place.
//!
//! ## What's forwarded
//!
//! Downstream -> daemon: tools, resources (including `ui://` mcp-ui
//! resources -- the bridge has no URI-scheme awareness of its own; it just
//! forwards `read_resource` verbatim and the daemon does its normal `ui://`
//! routing on the other end), Skills, skill directories, prompts, `complete`, and
//! the SEP-2663 task extension (`tasks/get`, `tasks/update`, and
//! `tasks/cancel`) plus the generic `CustomRequest` escape hatch. MRTR
//! `input_required` and task responses are forwarded without collapsing
//! them to complete-only results.
//!
//! Downstream -> daemon notifications (`cancelled`, `progress`, and custom
//! notifications) are forwarded too, so
//! cancelling a call through the bridge actually interrupts it on the real
//! daemon.
//!
//! Daemon -> downstream: `get_info()` mirrors the real daemon's actual
//! `ServerConfig` (fetched from the connection's own `peer_info()`, populated
//! by protocol discovery) instead of hand-declaring a capability
//! subset -- otherwise a downstream client could see a capability set (e.g.
//! `extensions` for mcp-ui) that doesn't match what the daemon it's
//! actually talking to supports. `BridgeClientHandler` advertises the
//! capabilities required for MRTR, and the bridge uses the one-round helpers
//! so `input_required` results are returned to the downstream client unchanged.

use std::{borrow::Cow, future::Future};

mod events;

use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResponse, CancelTaskParams, CancelTaskRequest,
    ClientConfig, ClientNotification, ClientRequest, CompleteRequest, CompleteRequestParams,
    CompleteResult, CustomNotification, CustomRequest, CustomResult, DiscoverResult,
    GetPromptRequest, GetPromptRequestParams, GetPromptResponse, GetSkillRequest,
    GetSkillRequestParams, GetSkillResult, GetTaskParams, GetTaskRequest, GetTaskResult,
    Implementation, InitializeRequestParams, InitializeResult, ListPromptsRequest,
    ListPromptsResult, ListResourceTemplatesRequest, ListResourceTemplatesResult,
    ListResourcesRequest, ListResourcesResult, ListSkillsRequest, ListSkillsResult,
    ListToolsRequest, ListToolsResult, PaginatedRequestParams, ProgressNotificationParam,
    ProtocolVersion, ReadResourceDirectoryRequest, ReadResourceDirectoryRequestParams,
    ReadResourceDirectoryResult, ReadResourceRequest, ReadResourceRequestParams,
    ReadResourceResponse, ServerConfig, ServerNotification, ServerResult, SubscriptionFilter,
    UpdateTaskParams, UpdateTaskRequest,
};
use rmcp::service::{
    NotificationContext, Peer, PeerRequestOptions, RequestContext, RunningService, ServiceError,
    SubscriptionContext,
};
use rmcp::{ClientHandler, ErrorData, RoleClient, RoleServer, ServerHandler};

use labby_gateway::upstream::pool::is_task_acknowledgement;
use labby_runtime::agent_error::AgentErrorContext;

use crate::mcp::agent_error::internal as internal_agent_error;

/// `ClientHandler` for the bridge's outbound connection to the real daemon.
///
/// It advertises form elicitation because the bridge can preserve an MRTR
/// `input_required` result for its downstream client. It does not implement
/// the removed server-initiated request callbacks.
#[derive(Clone)]
pub struct BridgeClientHandler {
    progress: tokio::sync::broadcast::Sender<ProgressNotificationParam>,
    /// `notifications/events/*` from the daemon, matched to the downstream
    /// `events/stream` request by subscription id in `events.rs`.
    events: tokio::sync::broadcast::Sender<CustomNotification>,
    /// The persistent (stdio) downstream session and the client capabilities
    /// it last presented, for upstream extension notifications the daemon
    /// relays. Stateless HTTP proxy sessions are never recorded: their peers
    /// are per request and may belong to different callers.
    extension_downstream: std::sync::Arc<std::sync::RwLock<Option<ExtensionDownstream>>>,
}

#[derive(Clone)]
struct ExtensionDownstream {
    peer: Peer<RoleServer>,
    capabilities: rmcp::model::ClientCapabilities,
}

impl BridgeClientHandler {
    pub fn new() -> Self {
        Self {
            progress: tokio::sync::broadcast::Sender::new(64),
            events: tokio::sync::broadcast::Sender::new(256),
            extension_downstream: std::sync::Arc::default(),
        }
    }

    fn record_extension_downstream(
        &self,
        peer: &Peer<RoleServer>,
        capabilities: Option<rmcp::model::ClientCapabilities>,
    ) {
        let mut slot = self
            .extension_downstream
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(ExtensionDownstream {
            peer: peer.clone(),
            capabilities: capabilities.unwrap_or_default(),
        });
    }
}

impl Default for BridgeClientHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientHandler for BridgeClientHandler {
    async fn on_progress(
        &self,
        notification: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        drop(self.progress.send(notification));
    }

    /// Relay an upstream extension notification (already attributed by the
    /// daemon) to the bridge's persistent downstream session when that client
    /// declared the extension. Labby-owned extensions are not passed here, except
    /// `notifications/events/*`, which feed the bridge's own `events/stream` relay.
    async fn on_custom_notification(
        &self,
        mut notification: CustomNotification,
        context: NotificationContext<RoleClient>,
    ) {
        if events::is_event_notification(&notification) {
            // A custom notification keeps its `_meta`, and so the subscription
            // id the stream relay matches on, in its extensions. rmcp moves
            // those into the context before calling us, so put them back.
            *rmcp::model::GetExtensions::extensions_mut(&mut notification) = context.extensions;
            drop(self.events.send(notification));
            return;
        }
        let downstream = self
            .extension_downstream
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(downstream) = downstream else {
            return;
        };
        if !labby_gateway::upstream::pool::extensions::client_declares_notification(
            &downstream.capabilities,
            &notification.method,
        ) || downstream.peer.is_transport_closed()
        {
            return;
        }
        // Keep the daemon's `_meta`, which names the upstream that sent it.
        labby_gateway::upstream::pool::extensions::restore_notification_meta(
            &mut notification,
            context.meta,
            &context.extensions,
        );
        if let Err(error) = downstream
            .peer
            .send_notification(ServerNotification::CustomNotification(notification))
            .await
        {
            tracing::debug!(
                surface = "mcp",
                service = "labby",
                action = "bridge.extension_notification",
                subsystem = "mcp_bridge",
                error = %error,
                "failed to relay an upstream extension notification downstream"
            );
        }
    }

    /// The bridge itself claims no fixed client capabilities. Each forwarded
    /// request carries the current downstream request metadata explicitly, so
    /// task and MRTR support are negotiated per request rather than frozen at
    /// bridge startup.
    fn get_info(&self) -> ClientConfig {
        let mut info = ClientConfig::default();
        info.client_info = Implementation::new("labby-bridge", env!("CARGO_PKG_VERSION"));
        info
    }
}

/// Transparent MCP bridge over a client peer. When constructed from a full
/// running service, `_service` retains transport ownership. Proxy runtimes may
/// instead retain that ownership externally and construct the bridge from a peer.
pub struct BridgeServerHandler {
    _service: Option<RunningService<RoleClient, BridgeClientHandler>>,
    peer: Peer<RoleClient>,
    client: BridgeClientHandler,
    tool_security_schemes: Option<serde_json::Value>,
    local_messages: Option<std::sync::Arc<super::session_messages::LocalMessageSession>>,
    stdio_channel: Option<(std::sync::Arc<super::claude_channel::ChannelSession>, usize)>,
    hide_bundled_skills: bool,
}

impl BridgeServerHandler {
    pub fn new(service: RunningService<RoleClient, BridgeClientHandler>) -> Self {
        let peer = service.peer().clone();
        Self {
            client: service.service().clone(),
            _service: Some(service),
            peer,
            tool_security_schemes: None,
            stdio_channel: None,
            local_messages: None,
            hide_bundled_skills: false,
        }
    }

    pub(crate) fn with_local_messages(
        mut self,
        messages: Option<std::sync::Arc<super::session_messages::LocalMessageSession>>,
    ) -> Self {
        self.local_messages = messages;
        self
    }

    pub(crate) fn with_stdio_channel(
        mut self,
        channel: Option<std::sync::Arc<super::claude_channel::ChannelSession>>,
        max_bytes: usize,
    ) -> Self {
        self.stdio_channel = channel.map(|channel| (channel, max_bytes));
        self
    }

    /// Leave Labby's bundled skills out of `skills/list` (`labby mcp --no-bundled-skills`).
    pub(crate) fn with_hidden_bundled_skills(mut self, hide: bool) -> Self {
        self.hide_bundled_skills = hide;
        self
    }

    /// Project tools against the authentication policy of the outer proxy.
    #[cfg(feature = "gateway")]
    pub(crate) fn with_tool_security_schemes(mut self, schemes: Option<serde_json::Value>) -> Self {
        self.tool_security_schemes = schemes;
        self
    }

    /// Build a transparent bridge over a peer whose connection ownership is
    /// retained by another runtime supervisor.
    #[must_use]
    pub fn from_peer(peer: Peer<RoleClient>, client: BridgeClientHandler) -> Self {
        Self {
            _service: None,
            client,
            peer,
            tool_security_schemes: None,
            stdio_channel: None,
            local_messages: None,
            hide_bundled_skills: false,
        }
    }
}

/// Error context for a bridged action: service is always `labby`, the action
/// is namespaced under `bridge.`.
fn bridge_context(action: &str) -> AgentErrorContext {
    AgentErrorContext::for_service_action("labby", format!("bridge.{action}"))
}

/// Reshape a daemon `resources/read` error for this bridge's own client.
///
/// The daemon already answered with the not-found code for the bridge↔daemon
/// session's protocol version. A recognised not-found goes back as `-32002`
/// (message and data unchanged apart from Labby's marker) so rmcp gives the
/// bridge's client the code for *its* version; every other error passes
/// through untouched.
fn bridged_resource_read_error(error: ErrorData) -> ErrorData {
    if crate::mcp::resource_errors::is_resource_not_found(&error) {
        crate::mcp::resource_errors::as_resource_not_found(error)
    } else {
        error
    }
}

fn bridge_error(action: &str, error: ServiceError) -> ErrorData {
    if let ServiceError::McpError(error) = error {
        tracing::warn!(
            surface = "mcp",
            service = "labby",
            action = format!("bridge.{action}"),
            subsystem = "mcp_bridge",
            error_code = error.code.0,
            "bridged request to live daemon failed"
        );
        return error;
    }

    let transport_error = labby_runtime::agent_error::sanitize_error_text(&error.to_string(), 4096);
    let (message, kind) = if matches!(error, ServiceError::TransportClosed) {
        (
            "The canonical Labby daemon closed the bridge before returning a response. The request may have been accepted or may still be finishing; inspect the daemon trace before retrying.",
            "bridge_transport_closed",
        )
    } else if let ServiceError::ResponseTooLarge { max_line_length } = error {
        // The SDK's own text is advice for whoever builds this program.
        tracing::warn!(
            surface = "mcp",
            service = "labby",
            action = format!("bridge.{action}"),
            subsystem = "mcp_bridge",
            error_kind = "response_too_large",
            max_line_length,
            "bridged answer was dropped"
        );
        return internal_agent_error(
            "response_too_large",
            format!(
                "The answer is larger than the {max_line_length} bytes that Labby reads at once, so it was dropped. Ask for less, or raise `LABBY_UPSTREAM_MAX_RESPONSE_BYTES` and restart."
            ),
            None,
            &bridge_context(action),
        );
    } else {
        (
            "The Labby MCP bridge could not complete the request against the canonical daemon.",
            "bridge_transport_error",
        )
    };
    tracing::warn!(
        surface = "mcp",
        service = "labby",
        action = format!("bridge.{action}"),
        subsystem = "mcp_bridge",
        error_kind = kind,
        cause = %transport_error,
        "bridged request to live daemon failed"
    );
    let mut context = bridge_context(action);
    context.cause = Some(transport_error);
    internal_agent_error("bridge_transport_error", message, None, &context)
}

/// The live daemon replied to a raw `send_request` with a `ServerResult`
/// variant other than the one the wire method promises -- e.g. anything but
/// `CreateTaskResult` for a task-mode `tools/call`. Not expected in
/// practice; only reachable if the daemon itself violates the SEP-1319
/// contract.
fn unexpected_response(action: &str) -> ErrorData {
    tracing::warn!(
        surface = "mcp",
        service = "labby",
        action = format!("bridge.{action}"),
        subsystem = "mcp_bridge",
        error_kind = "unexpected_response",
        "live daemon returned an unexpected result type"
    );
    let context = bridge_context(action);
    internal_agent_error(
        "unexpected_response",
        format!(
            "The canonical Labby daemon returned an unexpected result for bridge action `{action}`."
        ),
        None,
        &context,
    )
}

impl BridgeServerHandler {
    /// Forward one downstream request with its current request metadata and
    /// cancellation token. Explicit metadata overrides the bridge connection
    /// defaults, which keeps capability negotiation request-scoped.
    async fn forward_request(
        &self,
        request: ClientRequest,
        context: &RequestContext<RoleServer>,
        action: &str,
    ) -> Result<ServerResult, ErrorData> {
        let mut meta = context.meta.clone();
        // Legacy initialize stores clientInfo on the peer, outside per-request
        // metadata. Carry the effective descriptive identity across the bridge;
        // modern request metadata still wins when it is present.
        if let Some(client_info) = context.client_info() {
            meta.set_client_info(client_info);
        }
        // Likewise the input capabilities a legacy client declared once at
        // initialize, so the daemon may ask for input the bridge can then
        // downgrade into legacy requests on this session.
        super::legacy_input::advertise_declared_capabilities(&mut meta, context);
        if bridge_session_is_persistent(&context.extensions) {
            self.client
                .record_extension_downstream(&context.peer, meta.client_capabilities());
        }
        let options = PeerRequestOptions::no_options().with_meta(meta);
        let downstream_token = context.meta.get_progress_token();
        let mut updates = self.client.progress.subscribe();
        let mut handle = self
            .peer
            .send_cancellable_request(request, options)
            .await
            .map_err(|error| bridge_error(action, error))?;

        loop {
            tokio::select! {
                () = context.ct.cancelled() => {
                    handle
                        .cancel(Some("downstream request cancelled".to_string()))
                        .await
                        .map_err(|error| bridge_error(action, error))?;
                    let context = bridge_context(action);
                    return Err(internal_agent_error(
                        "cancelled",
                        format!("Bridge request `{action}` was cancelled by the downstream caller."),
                        None,
                        &context,
                    ))
                }
                update = updates.recv(), if downstream_token.is_some() => {
                    if let Ok(mut update) = update
                        && update.progress_token == handle.progress_token
                        && let Some(token) = &downstream_token {
                        update.progress_token = token.clone();
                        context.peer.notify_progress(update).await.map_err(|error| bridge_error(action, error))?;
                    }
                }
                response = &mut handle.rx => {
                    return response
                        .map_err(|_| bridge_error(action, ServiceError::TransportClosed))?
                        .map_err(|error| bridge_error(action, error))
                }
            }
        }
    }
}

impl BridgeServerHandler {
    /// Forward an MRTR-capable request and, for a legacy downstream session,
    /// answer any `input_required` on that session and retry (see
    /// `legacy_input`). The daemon's `requestState` is echoed verbatim.
    async fn forward_with_legacy_input<P: Clone>(
        &self,
        params: P,
        build: fn(P) -> ClientRequest,
        set_input: fn(&mut P, rmcp::model::InputResponses, Option<String>),
        context: &RequestContext<RoleServer>,
        action: &str,
    ) -> Result<ServerResult, ErrorData> {
        let first = self
            .forward_request(build(params.clone()), context, action)
            .await?;
        super::legacy_input::drive_legacy_input_rounds(
            context,
            super::legacy_input::DEFAULT_LEGACY_INPUT_TIMEOUT,
            action,
            first,
            |responses, state| {
                let mut retry = params.clone();
                set_input(&mut retry, responses, state);
                self.forward_request(build(retry), context, action)
            },
        )
        .await
    }

    /// Relay the daemon's catalog notifications to a legacy downstream
    /// session, which cannot open `subscriptions/listen` itself.
    ///
    /// The bridge opens one modern subscription to the daemon on the
    /// session's behalf. The daemon filters it against the bridge
    /// connection's own caller, route and subject, exactly as it filters any
    /// subscription, so the session hears only about changes it can see.
    fn spawn_legacy_change_relay(&self, downstream: Peer<RoleServer>) {
        let advertised = self.get_info().capabilities;
        let tools = advertised.tools.as_ref().and_then(|c| c.list_changed) == Some(true);
        let prompts = advertised.prompts.as_ref().and_then(|c| c.list_changed) == Some(true);
        let resources = advertised.resources.as_ref().and_then(|c| c.list_changed) == Some(true);
        // A legacy session that declared Events hears event-type changes as a
        // plain `notifications/events/list_changed` on the session.
        let events = advertised
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.get(super::agent_events::EVENTS_EXTENSION))
            .and_then(|settings| settings.get("listChanged"))
            == Some(&serde_json::Value::Bool(true))
            && downstream.peer_info().is_some_and(|info| {
                info.capabilities
                    .extensions
                    .as_ref()
                    .is_some_and(|extensions| {
                        extensions.contains_key(super::agent_events::EVENTS_EXTENSION)
                    })
            });
        if !(tools || prompts || resources || events) {
            return;
        }
        let mut filter = SubscriptionFilter::builder();
        if tools {
            filter = filter.tools_list_changed();
        }
        if prompts {
            filter = filter.prompts_list_changed();
        }
        if resources {
            filter = filter.resources_list_changed();
        }
        if events {
            filter = filter.extension(super::agent_events::EVENTS_LIST_CHANGED_FILTER);
        }
        let filter = filter.build();
        let upstream = self.peer.clone();
        tokio::spawn(async move {
            let mut stream = match upstream.listen(filter).await {
                Ok(stream) => stream,
                Err(error) => {
                    tracing::warn!(
                        surface = "mcp",
                        service = "labby",
                        action = "bridge.subscriptions.legacy_relay",
                        subsystem = "mcp_bridge",
                        error = %error,
                        "could not subscribe to daemon catalog changes for a legacy session"
                    );
                    return;
                }
            };
            // rmcp has no session-end hook; stop once the downstream closes.
            let mut closed_poll = tokio::time::interval(std::time::Duration::from_secs(2));
            loop {
                tokio::select! {
                    _ = closed_poll.tick() => {
                        if downstream.is_transport_closed() {
                            drop(stream.cancel().await);
                            return;
                        }
                    }
                    notification = stream.next() => {
                        let delivered = match notification {
                            Ok(Some(ServerNotification::ToolListChangedNotification(_))) => {
                                downstream.notify_tool_list_changed().await
                            }
                            Ok(Some(ServerNotification::PromptListChangedNotification(_))) => {
                                downstream.notify_prompt_list_changed().await
                            }
                            Ok(Some(ServerNotification::ResourceListChangedNotification(_))) => {
                                downstream.notify_resource_list_changed().await
                            }
                            Ok(Some(ServerNotification::CustomNotification(notification)))
                                if notification.method == super::agent_events::EVENTS_LIST_CHANGED =>
                            {
                                downstream
                                    .send_notification(ServerNotification::CustomNotification(
                                        CustomNotification::new(
                                            notification.method,
                                            notification.params,
                                        ),
                                    ))
                                    .await
                            }
                            Ok(Some(_)) => Ok(()),
                            Ok(None) | Err(_) => return,
                        };
                        if delivered.is_err() {
                            drop(stream.cancel().await);
                            return;
                        }
                    }
                }
            }
        });
    }
}

/// A bridge serves stdio (persistent) or the stateless HTTP proxy; only the
/// latter puts HTTP request parts in the extensions.
fn bridge_session_is_persistent(extensions: &rmcp::model::Extensions) -> bool {
    extensions.get::<axum::http::request::Parts>().is_none()
}

/// What of a subscription goes on to the daemon. That decides what it takes on
/// only after the bridge has acknowledged, so what no Labby follows is left out
/// here, and so are fields of extensions whose notices the bridge does not
/// relay. Where nothing else was asked, the daemon refuses it with its reasons.
fn passed_on(requested: &SubscriptionFilter) -> SubscriptionFilter {
    let mut left = requested.clone();
    left.extensions
        .retain(|field, _| field == super::agent_events::EVENTS_LIST_CHANGED_FILTER);
    left.resource_subscriptions = left.resource_subscriptions.take().and_then(|mut uris| {
        uris.retain(|uri| !super::own_resources::is_never_followed(uri));
        (!uris.is_empty()).then_some(uris)
    });
    if left == SubscriptionFilter::default() {
        left.resource_subscriptions
            .clone_from(&requested.resource_subscriptions);
    }
    left
}

impl BridgeServerHandler {
    /// Mirror the real daemon's actual advertised `ServerConfig` -- fetched
    /// from the connection's `peer_info()`, populated by the initialize
    /// handshake when the bridge connected -- rather than hand-declaring a
    /// capability subset that could drift from what the daemon truly
    /// supports (e.g. the `extensions` capability mcp-ui widgets need).
    fn daemon_info(&self) -> ServerConfig {
        let mut info = self
            .peer
            .peer_info()
            .map(|info| {
                let mut server_info = ServerConfig::new(info.capabilities.clone())
                    .with_protocol_version(info.protocol_version.clone())
                    .with_server_info(
                        info.server_info
                            .clone()
                            .unwrap_or_else(Implementation::from_build_env),
                    );
                if let Some(instructions) = info.instructions.clone() {
                    server_info = server_info.with_instructions(instructions);
                }
                server_info.meta = info.meta.clone();
                server_info
            })
            .unwrap_or_else(|| ServerConfig::new(Default::default()));
        // The legacy `events` key promised webhook registration, which needs a
        // direct HTTP caller. The SEP-3415 extension stays: the bridge relays
        // list, poll and stream, and reports webhook delivery as unsupported.
        info.capabilities.extra.remove("events");
        if let Some(meta) = &mut info.meta {
            meta.remove(super::claude_channel::BRIDGE_BINDING_META);
        }
        if self.stdio_channel.is_some() {
            super::claude_channel::ChannelSession::advertise(&mut info.capabilities);
            super::claude_channel::ChannelSession::add_instructions(
                &mut info.instructions,
                self.local_messages.is_some(),
            );
        }
        info
    }
}

impl ServerHandler for BridgeServerHandler {
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        if self.stdio_channel.is_some() {
            return Cow::Borrowed(super::claude_channel::protocol_versions());
        }
        Cow::Borrowed(ProtocolVersion::KNOWN_VERSIONS)
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        tracing::warn!(
            surface = "mcp",
            service = "labby",
            action = "bridge.lifecycle.compat_legacy_initialize",
            subsystem = "mcp_bridge",
            requested_protocol_version = %request.protocol_version,
            client_name = %request.client_info.name,
            client_version = %request.client_info.version,
            "adapting legacy MCP initialize lifecycle on stdio bridge"
        );
        context.peer.set_peer_info(request.clone());
        let mut info = self.daemon_info();
        info.protocol_version = request.protocol_version;
        // A legacy session hears about changes only on the session itself.
        // `on_initialized` relays list changes on a persistent (stdio) session;
        // the bridge has no `resources/subscribe` relay, so that flag is
        // always withheld from legacy sessions.
        super::server::withhold_legacy_unusable_capabilities(
            &mut info,
            bridge_session_is_persistent(&context.extensions),
        );
        if let Some(resources) = info.capabilities.resources.as_mut() {
            resources.subscribe = None;
        }
        Ok(info)
    }

    async fn discover(
        &self,
        _context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            self.daemon_info(),
        ))
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        Some(passed_on(requested))
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        let mut upstream = self
            .peer
            .listen(context.accepted().clone())
            .await
            .map_err(|error| bridge_error("subscriptions.listen", error))?;
        let uris = |filter: &SubscriptionFilter| {
            let uris = filter.resource_subscriptions.as_ref();
            uris.map_or(0, Vec::len)
        };
        if uris(upstream.acknowledged()) < uris(context.accepted()) {
            tracing::warn!(
                surface = "mcp",
                service = "bridge",
                action = "subscriptions.relay",
                requested_resource_count = uris(context.accepted()),
                accepted_resource_count = uris(upstream.acknowledged()),
                "Labby does not follow some of the requested resources"
            );
        }
        let sink = context.sink().clone();

        loop {
            tokio::select! {
                _ = context.cancelled() => {
                    drop(upstream.cancel().await);
                    return Ok(());
                }
                notification = upstream.next() => {
                    match notification.map_err(|error| bridge_error("subscriptions.relay", error))? {
                        Some(notification @ (
                            ServerNotification::ToolListChangedNotification(_)
                            | ServerNotification::ResourceListChangedNotification(_)
                            | ServerNotification::PromptListChangedNotification(_)
                            | ServerNotification::ResourceUpdatedNotification(_)
                        )) => sink.send(notification).await.map_err(|error| {
                            let mut error_context = bridge_context("subscriptions.relay");
                            error_context.cause = Some(
                                labby_runtime::agent_error::sanitize_error_text(&error.to_string(), 4096),
                            );
                            internal_agent_error(
                                "bridge_transport_error",
                                "The Labby MCP bridge failed to relay a subscription notification.",
                                None,
                                &error_context,
                            )
                        })?,
                        Some(ServerNotification::CustomNotification(notification))
                            if notification.method == super::agent_events::EVENTS_LIST_CHANGED =>
                        {
                            // The daemon's `_meta` names its own subscription;
                            // the sink tags it with this stream's id instead.
                            let relayed = CustomNotification::new(
                                notification.method,
                                notification.params,
                            );
                            sink.send_extension(super::agent_events::EVENTS_LIST_CHANGED_FILTER, relayed)
                                .await
                                .map_err(|error| {
                                    let mut error_context = bridge_context("subscriptions.relay");
                                    error_context.cause = Some(
                                        labby_runtime::agent_error::sanitize_error_text(&error.to_string(), 4096),
                                    );
                                    internal_agent_error(
                                        "bridge_transport_error",
                                        "The Labby MCP bridge failed to relay a subscription notification.",
                                        None,
                                        &error_context,
                                    )
                                })?;
                        }
                        Some(_) => {}
                        None => return Ok(()),
                    }
                }
            }
        }
    }

    fn get_info(&self) -> ServerConfig {
        let mut info = self.daemon_info();
        super::resource_operations::open_directory_read(&mut info.capabilities);
        info
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        if context.peer.peer_info().is_some()
            && let Some((channel, _)) = &self.stdio_channel
        {
            channel.initialized();
        }
        if bridge_session_is_persistent(&context.extensions)
            && context.peer.peer_info().is_some_and(|info| {
                info.protocol_version.as_str() < ProtocolVersion::V_2026_07_28.as_str()
            })
        {
            self.spawn_legacy_change_relay(context.peer.clone());
        }
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let first_page = request
            .as_ref()
            .is_none_or(|params| params.cursor.is_none());
        let request = request
            .map(ListToolsRequest::with_param)
            .unwrap_or_default();
        match self
            .forward_request(
                ClientRequest::ListToolsRequest(request),
                &context,
                "list_tools",
            )
            .await?
        {
            ServerResult::ListToolsResult(mut result) => {
                result.tools.retain(|tool| {
                    tool.name.as_ref() != super::session_messages::TOOL_NAME
                        && !labby_gateway::upstream::is_transport_local_tool(tool)
                });
                if first_page
                    && self
                        .local_messages
                        .as_ref()
                        .is_some_and(|local| local.visible())
                {
                    result.tools.push(
                        super::permanent_tools::PermanentToolRegistry::new()
                            .session_messages_tool(),
                    );
                }
                if let Some(schemes) = &self.tool_security_schemes {
                    result.tools = result
                        .tools
                        .into_iter()
                        .map(|tool| {
                            crate::mcp::permanent_tools::with_security_schemes(
                                tool,
                                schemes.clone(),
                            )
                        })
                        .collect();
                }
                Ok(result)
            }
            _ => Err(unexpected_response("list_tools")),
        }
    }

    async fn call_tool(
        &self,
        mut request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name.as_ref() == super::session_messages::TOOL_NAME {
            let local = self
                .local_messages
                .as_ref()
                .ok_or_else(super::session_messages::hidden)?;
            let binding = local
                .authorize()
                .await
                .map_err(super::session_messages::tool_error)?;
            return super::session_messages::execute(&local.store, binding, request).await;
        }
        let control = if let Some((channel, max_bytes)) = &self.stdio_channel
            && matches!(
                request.name.as_ref(),
                super::catalog::CODE_MODE_TOOL_NAME
                    | super::catalog::CODE_MODE_UI_TOOL_NAME
                    | super::catalog::CODE_MODE_READ_TOOL_NAME
            )
            && let Some(args) = &mut request.arguments
            && (args.contains_key("notification_inbox") || args.contains_key("ack_notifications"))
        {
            let mut input = serde_json::Map::new();
            for key in ["notification_inbox", "ack_notifications"] {
                if let Some(value) = args.remove(key) {
                    input.insert(key.to_owned(), value);
                }
            }
            let input = super::call_tool_codemode::notices::NoticeInput::parse(
                &input,
                request.name.as_ref() == super::catalog::CODE_MODE_READ_TOOL_NAME,
            )
            .map_err(|error| ErrorData::invalid_params(error.to_string(), None))?;
            Some((channel, input, *max_bytes))
        } else {
            None
        };
        match self
            .forward_with_legacy_input(
                request,
                |request| ClientRequest::CallToolRequest(CallToolRequest::new(request)),
                |request, responses, state| {
                    request.input_responses = Some(responses);
                    request.request_state = state;
                },
                &context,
                "call_tool",
            )
            .await?
        {
            ServerResult::CallToolResult(mut result) => {
                // Code Mode adds an execution ID only after admitting the
                // call. Validation errors must leave local controls untouched.
                if let Some((channel, input, max_bytes)) = control
                    && result.structured_content.as_ref().is_some_and(|trace| {
                        trace.get("kind").and_then(serde_json::Value::as_str)
                            == Some("code_mode_execute_trace")
                            && trace
                                .get("execution_id")
                                .is_some_and(serde_json::Value::is_string)
                    })
                {
                    let (register, ack_count) = input.shape();
                    match super::call_tool_codemode::notices::prepare_for_recipient(
                        channel.store.clone(),
                        Some(channel.recipient.clone()),
                        None,
                        input,
                    )
                    .await
                    {
                        Ok(control) => control.attach(&mut result, max_bytes).await,
                        Err(error) => {
                            tracing::warn!(
                                subsystem = "agent_notifications",
                                operation = "bridge_controls",
                                kind = error.kind(),
                                register,
                                ack_count,
                                "bridge notice controls could not settle"
                            );
                            // The script already ran on the daemon; report the
                            // control failure as a typed field, not an error.
                            super::call_tool_codemode::notices::mark_unsettled(
                                &mut result,
                                error,
                                max_bytes,
                            );
                        }
                    }
                }
                Ok(super::files_extension::for_stdio_client(
                    CallToolResponse::Complete(result),
                ))
            }
            ServerResult::InputRequiredResult(result) => Ok(
                super::files_extension::for_stdio_client(CallToolResponse::InputRequired(result)),
            ),
            ServerResult::CreateTaskResult(result) => Ok(CallToolResponse::Task(result)),
            _ => Err(unexpected_response("call_tool")),
        }
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let request = request
            .map(ListResourcesRequest::with_param)
            .unwrap_or_default();
        match self
            .forward_request(
                ClientRequest::ListResourcesRequest(request),
                &context,
                "list_resources",
            )
            .await?
        {
            ServerResult::ListResourcesResult(result) => Ok(result),
            _ => Err(unexpected_response("list_resources")),
        }
    }

    async fn list_resource_templates(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        let request = request
            .map(ListResourceTemplatesRequest::with_param)
            .unwrap_or_default();
        match self
            .forward_request(
                ClientRequest::ListResourceTemplatesRequest(request),
                &context,
                "list_resource_templates",
            )
            .await?
        {
            ServerResult::ListResourceTemplatesResult(result) => Ok(result),
            _ => Err(unexpected_response("list_resource_templates")),
        }
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        match self
            .forward_with_legacy_input(
                request,
                |request| ClientRequest::ReadResourceRequest(ReadResourceRequest::new(request)),
                |request, responses, state| {
                    request.input_responses = Some(responses);
                    request.request_state = state;
                },
                &context,
                "read_resource",
            )
            .await
            .map_err(bridged_resource_read_error)?
        {
            ServerResult::ReadResourceResult(result) => Ok(ReadResourceResponse::Complete(result)),
            ServerResult::InputRequiredResult(result) => {
                Ok(ReadResourceResponse::InputRequired(result))
            }
            _ => Err(unexpected_response("read_resource")),
        }
    }

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let request = request
            .map(ListPromptsRequest::with_param)
            .unwrap_or_default();
        match self
            .forward_request(
                ClientRequest::ListPromptsRequest(request),
                &context,
                "list_prompts",
            )
            .await?
        {
            ServerResult::ListPromptsResult(result) => Ok(result),
            _ => Err(unexpected_response("list_prompts")),
        }
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        match self
            .forward_with_legacy_input(
                request,
                |request| ClientRequest::GetPromptRequest(GetPromptRequest::new(request)),
                |request, responses, state| {
                    request.input_responses = Some(responses);
                    request.request_state = state;
                },
                &context,
                "get_prompt",
            )
            .await?
        {
            ServerResult::GetPromptResult(result) => Ok(GetPromptResponse::Complete(result)),
            ServerResult::InputRequiredResult(result) => {
                Ok(GetPromptResponse::InputRequired(result))
            }
            _ => Err(unexpected_response("get_prompt")),
        }
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, ErrorData> {
        match self
            .forward_request(
                ClientRequest::CompleteRequest(CompleteRequest::new(request)),
                &context,
                "complete",
            )
            .await?
        {
            ServerResult::CompleteResult(result) => Ok(result),
            _ => Err(unexpected_response("complete")),
        }
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        match self
            .forward_request(
                ClientRequest::GetTaskRequest(GetTaskRequest::new(request)),
                &context,
                "get_task",
            )
            .await?
        {
            ServerResult::GetTaskResult(result) => Ok(result),
            _ => Err(unexpected_response("get_task")),
        }
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let result = self
            .forward_request(
                ClientRequest::UpdateTaskRequest(UpdateTaskRequest::new(request)),
                &context,
                "update_task",
            )
            .await?;
        if is_task_acknowledgement(&result) {
            Ok(())
        } else {
            Err(unexpected_response("update_task"))
        }
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let result = self
            .forward_request(
                ClientRequest::CancelTaskRequest(CancelTaskRequest::new(request)),
                &context,
                "cancel_task",
            )
            .await?;
        if is_task_acknowledgement(&result) {
            Ok(())
        } else {
            Err(unexpected_response("cancel_task"))
        }
    }

    fn list_skills(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListSkillsResult, ErrorData>> + Send {
        Box::pin(async move {
            let request = request
                .map(ListSkillsRequest::with_param)
                .unwrap_or_default();
            match self
                .forward_request(
                    ClientRequest::ListSkillsRequest(request),
                    &context,
                    "list_skills",
                )
                .await?
            {
                ServerResult::ListSkillsResult(mut result) => {
                    if self.hide_bundled_skills {
                        result
                            .skills
                            .retain(|skill| !crate::skills::is_bundled_skill_uri(&skill.uri));
                    }
                    Ok(result)
                }
                _ => Err(unexpected_response("list_skills")),
            }
        })
    }

    fn get_skill(
        &self,
        request: GetSkillRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<GetSkillResult, ErrorData>> + Send {
        Box::pin(async move {
            match self
                .forward_request(
                    ClientRequest::GetSkillRequest(GetSkillRequest::new(request)),
                    &context,
                    "get_skill",
                )
                .await?
            {
                ServerResult::GetSkillResult(result) => Ok(result),
                _ => Err(unexpected_response("get_skill")),
            }
        })
    }

    fn read_resource_directory(
        &self,
        request: ReadResourceDirectoryRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ReadResourceDirectoryResult, ErrorData>> + Send {
        Box::pin(async move {
            match self
                .forward_request(
                    ClientRequest::ReadResourceDirectoryRequest(ReadResourceDirectoryRequest::new(
                        request,
                    )),
                    &context,
                    "read_resource_directory",
                )
                .await?
            {
                ServerResult::ListResourcesResult(result) => Ok(result),
                _ => Err(unexpected_response("read_resource_directory")),
            }
        })
    }

    /// Generic escape hatch for any method neither side has typed support
    /// for. Forwarded verbatim so a downstream client and the real daemon
    /// can negotiate a custom method through the bridge transparently.
    async fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        if super::agent_events::is_method(&request.method) {
            return self.handle_event_request(request, context).await;
        }
        match self
            .forward_request(
                ClientRequest::CustomRequest(request),
                &context,
                "custom_request",
            )
            .await?
        {
            ServerResult::CustomResult(result) => Ok(result),
            _ => Err(unexpected_response("custom_request")),
        }
    }

    async fn on_custom_notification(
        &self,
        mut notification: CustomNotification,
        context: NotificationContext<RoleServer>,
    ) {
        // rmcp moved the client's `_meta` into the context on receipt; put it
        // back so the daemon sees the notification the client sent.
        labby_gateway::upstream::pool::extensions::restore_notification_meta(
            &mut notification,
            context.meta,
            &context.extensions,
        );
        if let Err(error) = self
            .peer
            .send_notification(ClientNotification::CustomNotification(notification))
            .await
        {
            tracing::warn!(
                surface = "mcp",
                service = "labby",
                action = "bridge.on_custom_notification",
                subsystem = "mcp_bridge",
                error = %error,
                "failed to forward custom notification to live daemon"
            );
        }
    }

    // rmcp cancels the matching context.ct. forward_request then cancels the
    // daemon request by its outbound handle, which has a separate ID.
    async fn on_progress(
        &self,
        notification: ProgressNotificationParam,
        _context: NotificationContext<RoleServer>,
    ) {
        if let Err(error) = self.peer.notify_progress(notification).await {
            tracing::warn!(
                surface = "mcp",
                service = "labby",
                action = "bridge.notify_progress",
                subsystem = "mcp_bridge",
                error = %error,
                "failed to forward progress notification to live daemon"
            );
        }
    }
}

#[cfg(test)]
#[path = "bridge_error_tests.rs"]
mod error_tests;

#[cfg(test)]
mod tests {
    //! End-to-end proof that `BridgeServerHandler`/`BridgeClientHandler`
    //! actually forward across two independent in-memory connections, rather
    //! than short-circuiting.
    //!
    //! Topology (mirrors `labby-gateway`'s `RelayClientHandler` tests in
    //! `crates/labby-gateway/src/upstream/pool/relay.rs`, and the
    //! `connect_service` wiring in `crate::live_gateway`):
    //!
    //! ```text
    //! TestClient --(duplex #2)--> BridgeServerHandler --(duplex #1)--> FakeDaemonHandler
    //! ```
    //!
    //! `duplex #1` is the bridge's outbound connection to the "live daemon",
    //! served with `BridgeClientHandler` as the `ClientHandler`. `duplex #2`
    //! is the bridge's own inbound transport, served with
    //! `BridgeServerHandler`. A bare test-only `ClientHandler` drives that
    //! second connection to exercise every forwarded request/response path.
    use rmcp::model::GetMeta as _;
    use rmcp::model::{
        CancelTaskParams, CancelTaskRequest, ClientCapabilities, CustomRequest, DetailedTask,
        ErrorData as McpError, GetTaskParams, GetTaskRequest, RequestId, ServerCapabilities,
        ServerConfig, Task, TaskPayload, TaskStatus,
    };
    use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RequestContext, RunningService};
    use rmcp::{ClientHandler, RoleClient, RoleServer, ServerHandler, ServiceExt};
    use serde_json::json;

    use super::*;

    const IN_PROCESS_PEER_BUFFER_BYTES: usize = 256 * 1024;

    /// Canonical fake task id, asserted verbatim end-to-end to prove the
    /// data actually crossed both hops rather than being stubbed locally.
    const FAKE_TASK_ID: &str = "fake-task-42";

    #[test]
    fn bridge_error_preserves_daemon_mcp_error_code_message_and_data() {
        let daemon_error = ErrorData::invalid_params(
            "missing required parameter `query`",
            Some(json!({
                "kind": "missing_param",
                "param": "query"
            })),
        );

        let bridged = bridge_error("call_tool", ServiceError::McpError(daemon_error.clone()));

        assert_eq!(bridged.code, daemon_error.code);
        assert_eq!(bridged.message, daemon_error.message);
        assert_eq!(bridged.data, daemon_error.data);
    }

    #[test]
    fn bridged_resource_not_found_is_reshaped_for_the_bridge_client_version() {
        // The daemon session is modern, so its not-found arrives as -32602.
        let daemon = ErrorData::invalid_params(
            "Resource not found",
            Some(json!({"uri": "lab://upstream/alpha/missing"})),
        );
        let bridged = bridged_resource_read_error(daemon.clone());
        assert_eq!(bridged.code, rmcp::model::ErrorCode::RESOURCE_NOT_FOUND);
        assert_eq!(bridged.message, daemon.message);
        assert_eq!(
            bridged.data.as_ref().unwrap()["uri"],
            "lab://upstream/alpha/missing"
        );

        // Any other daemon error passes through untouched.
        let other = ErrorData::invalid_params("bad cursor", Some(json!({"cursor": "x"})));
        assert_eq!(bridged_resource_read_error(other.clone()), other);
    }

    #[test]
    fn bridge_error_explains_closed_daemon_connection_and_partial_side_effects() {
        let bridged = bridge_error("call_tool", ServiceError::TransportClosed);

        assert_eq!(bridged.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
        assert!(bridged.message.contains("may have been accepted"));
        let data = bridged.data.expect("bridge errors carry agent metadata");
        assert_eq!(data["kind"], "bridge_transport_error");
        assert!(
            data["cause"]
                .as_str()
                .is_some_and(|cause| { cause.to_ascii_lowercase().contains("transport") })
        );
    }

    fn fake_task() -> Task {
        Task::new(
            FAKE_TASK_ID.to_string(),
            TaskStatus::Working,
            "2026-01-01T00:00:00Z".to_string(),
            "2026-01-01T00:00:01Z".to_string(),
        )
        .with_status_message("doing the fake thing")
    }

    /// Minimal fake "live daemon" `ServerHandler`. Answers every forwarded
    /// method deterministically so the tests can assert exact round-trip
    /// fidelity through the bridge instead of a no-op stub.
    #[derive(Clone)]
    struct FakeDaemonHandler(tokio::sync::mpsc::Sender<String>);

    impl ServerHandler for FakeDaemonHandler {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(
                ServerCapabilities::builder()
                    .enable_tools()
                    .enable_tool_list_changed()
                    .enable_tasks()
                    .build(),
            )
        }

        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, McpError> {
            let tools = ["messages", "public"]
                .into_iter()
                .map(|name| {
                    serde_json::from_value(json!({"name": name, "inputSchema": {"type":"object"}}))
                        .unwrap()
                })
                .collect();
            Ok(ListToolsResult::with_all_items(tools))
        }

        fn accepted_subscription_filter(
            &self,
            requested: &SubscriptionFilter,
        ) -> Option<SubscriptionFilter> {
            Some(requested.clone())
        }

        async fn listen(&self, context: SubscriptionContext) -> Result<(), McpError> {
            if context.accepted().tools_list_changed == Some(true) {
                context.sink().notify_tool_list_changed().await.unwrap();
            }
            if context
                .accepted()
                .extension_enabled(super::super::agent_events::EVENTS_LIST_CHANGED_FILTER)
            {
                context
                    .sink()
                    .send_extension(
                        super::super::agent_events::EVENTS_LIST_CHANGED_FILTER,
                        CustomNotification::new(
                            super::super::agent_events::EVENTS_LIST_CHANGED,
                            None,
                        ),
                    )
                    .await
                    .unwrap();
            }
            context.cancelled().await;
            Ok(())
        }

        async fn on_custom_notification(
            &self,
            notification: CustomNotification,
            context: NotificationContext<RoleServer>,
        ) {
            let mut received = notification;
            labby_gateway::upstream::pool::extensions::restore_notification_meta(
                &mut received,
                context.meta,
                &context.extensions,
            );
            let meta = serde_json::to_string(&received.get_meta().0.0).unwrap();
            drop(
                self.0
                    .send(format!("notification {} {meta}", received.method))
                    .await,
            );
        }

        async fn call_tool(
            &self,
            request: CallToolRequestParams,
            context: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, McpError> {
            let token = context
                .meta
                .get_progress_token()
                .expect("daemon progress token");
            context
                .peer
                .notify_progress(
                    ProgressNotificationParam::new(token, 0.5)
                        .with_message(request.name.to_string()),
                )
                .await
                .unwrap();
            context.ct.cancelled().await;
            self.0.send(request.name.to_string()).await.unwrap();
            Ok(rmcp::model::CallToolResult::success(vec![]).into())
        }

        async fn get_task(
            &self,
            request: GetTaskParams,
            _context: RequestContext<RoleServer>,
        ) -> Result<GetTaskResult, McpError> {
            // Prove the request itself made it through: echo the requested
            // task id back in the status message instead of always
            // returning the same canned task.
            let mut task = fake_task();
            task.status_message = Some(format!("info-for:{}", request.task_id));
            Ok(GetTaskResult::new(DetailedTask::new(
                task,
                TaskPayload::Working,
            )))
        }

        async fn cancel_task(
            &self,
            request: CancelTaskParams,
            _context: RequestContext<RoleServer>,
        ) -> Result<(), McpError> {
            if request.task_id == FAKE_TASK_ID {
                Ok(())
            } else {
                Err(McpError::invalid_params("unexpected task id", None))
            }
        }

        async fn on_custom_request(
            &self,
            request: CustomRequest,
            context: RequestContext<RoleServer>,
        ) -> Result<CustomResult, McpError> {
            if request.method == "events/stream" {
                let late = request
                    .params
                    .as_ref()
                    .and_then(|params| params.get("lateTerminated"))
                    .is_some();
                return Ok(stream_tagged_events(&context, late).await);
            }
            Ok(CustomResult::new(serde_json::json!({
                "echoed_method": request.method,
                "echoed_params": request.params,
                "client_info": context.client_info(),
            })))
        }
    }

    /// Answer `events/stream` the way the daemon does: one notification for
    /// this stream, one for another stream, the stream's own event, then its
    /// `terminated`. With `late`, `terminated` follows the result by 200 ms,
    /// as when the result overtakes it on the way to the client.
    async fn stream_tagged_events(
        context: &RequestContext<RoleServer>,
        late: bool,
    ) -> CustomResult {
        use rmcp::model::GetMeta as _;
        let tagged = |method: &str, name: &str, id: RequestId| {
            let mut notification = CustomNotification::new(method, Some(json!({ "name": name })));
            notification.get_meta_mut().set_subscription_id(id);
            ServerNotification::CustomNotification(notification)
        };
        let own = context.id.clone();
        for notification in [
            tagged("notifications/events/active", "", own.clone()),
            tagged(
                "notifications/events/event",
                "other.subscription",
                RequestId::Number(987_654),
            ),
            tagged("notifications/events/event", "build.finished", own.clone()),
        ] {
            context.peer.send_notification(notification).await.unwrap();
        }
        let terminated = tagged("notifications/events/terminated", "", own.clone());
        if late {
            let peer = context.peer.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                drop(peer.send_notification(terminated).await);
            });
        } else {
            context.peer.send_notification(terminated).await.unwrap();
        }
        CustomResult::new(json!({
            "resultType": "complete",
            "_meta": { "io.modelcontextprotocol/subscriptionId": own.into_json_value() },
        }))
    }

    /// Bare test-only `ClientHandler` for the downstream (bridge-facing)
    /// side. The tests only ever *call* methods on the bridge, never receive
    /// server->client requests, so no elicitation/sampling/roots relay is
    /// needed here -- that half is covered by `BridgeClientHandler`'s own
    /// unit-level behavior and by `labby-gateway`'s `RelayClientHandler`
    /// tests for the analogous relay path.
    #[derive(Clone)]
    struct TestDownstreamClient(
        tokio::sync::broadcast::Sender<ProgressNotificationParam>,
        tokio::sync::broadcast::Sender<CustomNotification>,
    );

    impl ClientHandler for TestDownstreamClient {
        async fn on_progress(
            &self,
            update: ProgressNotificationParam,
            _context: NotificationContext<RoleClient>,
        ) {
            drop(self.0.send(update));
        }
        async fn on_custom_notification(
            &self,
            mut notification: CustomNotification,
            context: NotificationContext<RoleClient>,
        ) {
            *rmcp::model::GetExtensions::extensions_mut(&mut notification) = context.extensions;
            drop(self.1.send(notification));
        }
        fn get_info(&self) -> ClientConfig {
            let mut info = ClientConfig::default();
            info.client_info = Implementation::new("legacy-operator", "1.2.3");
            info.capabilities = ClientCapabilities::builder().enable_tasks().build();
            info
        }
    }

    /// A live bridge topology: the test client's peer for driving requests,
    /// plus the client service and server task retained for the duration
    /// of the test. Dropping either tears down its transport (the bridge's
    /// connection to the fake daemon is kept alive internally by
    /// `BridgeServerHandler::_service`, so it doesn't need a separate
    /// binding here).
    struct BridgeHarness {
        cancelled: tokio::sync::mpsc::Receiver<String>,
        peer: Peer<RoleClient>,
        _client_service: RunningService<RoleClient, TestDownstreamClient>,
        _bridge_task: tokio_util::task::AbortOnDropHandle<()>,
    }

    /// Wires up the full two-hop bridge topology:
    /// test client -> `BridgeServerHandler` -> `BridgeClientHandler` -> fake daemon.
    async fn wire_bridge_with_lifecycle(mode: ClientLifecycleMode) -> BridgeHarness {
        // Hop 1: bridge -> fake daemon, served with `BridgeClientHandler` so
        // the daemon's server->client requests would be relayed (unused by
        // these tests, but this is the real production wiring shape from
        // `live_gateway::connect_service`).
        let (daemon_transport, bridge_outbound_transport) =
            tokio::io::duplex(IN_PROCESS_PEER_BUFFER_BYTES);
        let (cancel_tx, cancelled) = tokio::sync::mpsc::channel(2);
        tokio::spawn(async move {
            if let Ok(running) = FakeDaemonHandler(cancel_tx).serve(daemon_transport).await {
                running.waiting().await.ok();
            }
        });
        let bridge_client_service: RunningService<RoleClient, BridgeClientHandler> =
            BridgeClientHandler::new()
                .serve_with_lifecycle(
                    bridge_outbound_transport,
                    ClientLifecycleMode::Discover {
                        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                    },
                )
                .await
                .expect("bridge connects to fake daemon");

        // Consume an outbound request ID to keep the two hops' counters distinct.
        bridge_client_service.peer().list_tools(None).await.unwrap();
        let bridge_handler = BridgeServerHandler::new(bridge_client_service);

        // Hop 2: test client -> bridge, served with the bridge's own
        // `ServerHandler` impl over its own independent in-memory transport.
        // Discovery does not complete server startup until the first application
        // request. Retain the server task independently so the client can send
        // that request after discovery, for either lifecycle.
        let (bridge_inbound_transport, client_transport) =
            tokio::io::duplex(IN_PROCESS_PEER_BUFFER_BYTES);
        let bridge_task = tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move {
            let service = bridge_handler
                .serve(bridge_inbound_transport)
                .await
                .expect("test client connects to bridge");
            service.waiting().await.expect("bridge service runs");
        }));
        let client_service: RunningService<RoleClient, TestDownstreamClient> =
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                TestDownstreamClient(
                    tokio::sync::broadcast::Sender::new(8),
                    tokio::sync::broadcast::Sender::new(8),
                )
                .serve_with_lifecycle(client_transport, mode),
            )
            .await
            .expect("test client handshake finishes within its deadline")
            .expect("test client transport connects");
        let peer = client_service.peer().clone();

        BridgeHarness {
            cancelled,
            peer,
            _client_service: client_service,
            _bridge_task: bridge_task,
        }
    }

    #[tokio::test]
    async fn bridge_relays_subscriptions_and_filters_transport_local_tools() {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let bridge = wire_bridge().await;
            let rows = bridge.peer.list_tools(None).await.unwrap().tools;
            assert_eq!(
                rows.iter()
                    .map(|tool| tool.name.as_ref())
                    .collect::<Vec<_>>(),
                vec!["public"]
            );
            let mut subscription = bridge
                .peer
                .listen(SubscriptionFilter::builder().tools_list_changed().build())
                .await
                .unwrap();
            assert!(matches!(
                subscription.next().await.unwrap(),
                Some(ServerNotification::ToolListChangedNotification(_))
            ));
            subscription.cancel().await.unwrap();
        })
        .await
        .expect("subscription and list complete across both hops");
    }

    #[test]
    fn bridge_does_not_acknowledge_what_no_labby_follows() {
        let status = "lab://gateway/status";
        let asked = |uris: &[&str]| {
            SubscriptionFilter::builder()
                .resource_subscriptions(uris.iter().copied())
                .build()
        };
        assert_eq!(
            passed_on(&asked(&["lab://catalog", status])),
            asked(&[status])
        );
        // The daemon gives the reasons where nothing is left.
        let nothing = asked(&["lab://catalog"]);
        assert_eq!(passed_on(&nothing), nothing);
        // The bridge does not relay what other extensions send.
        let mut more = asked(&[status]);
        for field in [
            crate::mcp::agent_events::EVENTS_LIST_CHANGED_FILTER,
            "fooListChanged",
        ] {
            more.extensions.insert(field.to_owned(), json!(true));
        }
        let fields: Vec<_> = passed_on(&more).extensions.into_iter().collect();
        assert_eq!(
            fields,
            [(
                crate::mcp::agent_events::EVENTS_LIST_CHANGED_FILTER.to_owned(),
                json!(true)
            )]
        );
    }

    #[tokio::test]
    async fn bridge_relays_events_list_changed_to_modern_listeners() {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let bridge = wire_bridge().await;
            let mut subscription = bridge
                .peer
                .listen(
                    SubscriptionFilter::builder()
                        .extension(super::super::agent_events::EVENTS_LIST_CHANGED_FILTER)
                        .build(),
                )
                .await
                .unwrap();
            assert!(
                subscription
                    .acknowledged()
                    .extension_enabled(super::super::agent_events::EVENTS_LIST_CHANGED_FILTER)
            );
            let Some(ServerNotification::CustomNotification(notification)) =
                subscription.next().await.unwrap()
            else {
                panic!("expected notifications/events/list_changed");
            };
            assert_eq!(
                notification.method,
                super::super::agent_events::EVENTS_LIST_CHANGED
            );
            subscription.cancel().await.unwrap();
        })
        .await
        .expect("the change crosses both hops");
    }

    #[tokio::test]
    async fn bridge_keeps_the_meta_of_a_client_custom_notification() {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut bridge = wire_bridge().await;
            // Discovery finishes server startup on the first request.
            bridge.peer.list_tools(None).await.unwrap();
            let mut notification =
                CustomNotification::new("notifications/acme/ping", Some(json!({"n": 1})));
            notification
                .get_meta_mut()
                .0
                .0
                .insert("acme/trace".to_owned(), json!("t-1"));
            bridge
                .peer
                .send_notification(ClientNotification::CustomNotification(notification))
                .await
                .unwrap();
            let received = bridge.cancelled.recv().await.expect("daemon notified");
            assert!(
                received.starts_with("notification notifications/acme/ping ")
                    && received.contains("\"acme/trace\":\"t-1\""),
                "the daemon sees the client's _meta: {received}"
            );
        })
        .await
        .expect("the notification reaches the daemon");
    }

    #[tokio::test]
    async fn bridge_routes_progress_and_cancellation_to_the_matching_call() {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut bridge = wire_bridge().await;
            let mut progress = bridge._client_service.service().0.subscribe();
            let first = bridge
                .peer
                .send_cancellable_request(
                    ClientRequest::CallToolRequest(CallToolRequest::new(
                        CallToolRequestParams::new("first"),
                    )),
                    PeerRequestOptions::no_options(),
                )
                .await
                .unwrap();
            let second = bridge
                .peer
                .send_cancellable_request(
                    ClientRequest::CallToolRequest(CallToolRequest::new(
                        CallToolRequestParams::new("second"),
                    )),
                    PeerRequestOptions::no_options(),
                )
                .await
                .unwrap();
            let mut updates = [
                progress.recv().await.unwrap(),
                progress.recv().await.unwrap(),
            ];
            updates.sort_by(|a, b| a.message.cmp(&b.message));
            assert_eq!(updates[0].message.as_deref(), Some("first"));
            assert_eq!(updates[0].progress_token, first.progress_token);
            assert_eq!(updates[1].message.as_deref(), Some("second"));
            assert_eq!(updates[1].progress_token, second.progress_token);
            second.cancel(None).await.unwrap();
            assert_eq!(bridge.cancelled.recv().await.as_deref(), Some("second"));
            first.cancel(None).await.unwrap();
            assert_eq!(bridge.cancelled.recv().await.as_deref(), Some("first"));
        })
        .await
        .expect("bridge forwards both progress and cancellation");
    }

    async fn wire_bridge() -> BridgeHarness {
        wire_bridge_with_lifecycle(ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        })
        .await
    }

    #[test]
    fn outbound_bridge_identifies_itself_without_claiming_downstream_identity() {
        let info = BridgeClientHandler::new().get_info();
        assert_eq!(info.client_info.name, "labby-bridge");
        assert_eq!(info.client_info.version, env!("CARGO_PKG_VERSION"));
    }

    #[tokio::test]
    async fn legacy_initialize_identity_reaches_daemon_on_subsequent_request() {
        let harness = wire_bridge_with_lifecycle(ClientLifecycleMode::Initialize).await;
        let response = harness
            .peer
            .send_request(ClientRequest::CustomRequest(CustomRequest::new(
                "x-lab/identity",
                None,
            )))
            .await
            .expect("legacy request crosses bridge");
        let ServerResult::CustomResult(CustomResult(value)) = response else {
            panic!("expected custom response");
        };
        assert_eq!(value["client_info"]["name"], "legacy-operator");
        assert_eq!(value["client_info"]["version"], "1.2.3");
    }

    #[tokio::test]
    async fn modern_request_identity_overrides_bridge_connection_identity() {
        let harness = wire_bridge().await;
        let mut meta = rmcp::model::RequestMetaObject::new();
        meta.set_client_info(Implementation::new("request-operator", "4.5.6"));
        let response = harness
            .peer
            .send_request_with_option(
                ClientRequest::CustomRequest(CustomRequest::new("x-lab/identity", None)),
                PeerRequestOptions::no_options().with_meta(meta),
            )
            .await
            .expect("modern request sent")
            .await_response()
            .await
            .expect("modern request crosses bridge");
        let ServerResult::CustomResult(CustomResult(value)) = response else {
            panic!("expected custom response");
        };
        assert_eq!(value["client_info"]["name"], "request-operator");
        assert_eq!(value["client_info"]["version"], "4.5.6");
    }

    #[tokio::test]
    async fn get_task_reaches_the_daemon_with_the_requested_id() {
        let harness = wire_bridge().await;

        let result = match harness
            .peer
            .send_request(ClientRequest::GetTaskRequest(GetTaskRequest::new(
                GetTaskParams::new(FAKE_TASK_ID),
            )))
            .await
            .expect("get_task round-trips through the bridge")
        {
            ServerResult::GetTaskResult(result) => result,
            other => panic!("expected GetTaskResult, got {other:?}"),
        };

        assert_eq!(result.task.task.task_id, FAKE_TASK_ID);
        // The daemon's fake handler stamps the requested task id into the
        // status message, proving the request params -- not just the
        // response -- crossed the bridge intact.
        assert_eq!(
            result.task.task.status_message.as_deref(),
            Some(format!("info-for:{FAKE_TASK_ID}").as_str())
        );
    }

    #[tokio::test]
    async fn cancel_task_reaches_the_daemon_and_returns_acknowledgement() {
        let harness = wire_bridge().await;

        match harness
            .peer
            .send_request(ClientRequest::CancelTaskRequest(CancelTaskRequest::new(
                CancelTaskParams::new(FAKE_TASK_ID),
            )))
            .await
            .expect("cancel_task round-trips through the bridge")
        {
            ServerResult::TaskAckResult(_) | ServerResult::EmptyResult(_) => {}
            other => panic!("expected task acknowledgement, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn custom_request_round_trips_method_and_params_through_the_daemon() {
        let harness = wire_bridge().await;

        let response = harness
            .peer
            .send_request(ClientRequest::CustomRequest(CustomRequest::new(
                "x-lab/probe",
                Some(serde_json::json!({"hello": "world"})),
            )))
            .await
            .expect("custom request round-trips through the bridge");

        let CustomResult(value) = match response {
            ServerResult::CustomResult(result) => result,
            other => panic!("expected CustomResult, got {other:?}"),
        };

        assert_eq!(value["echoed_method"], "x-lab/probe");
        assert_eq!(value["echoed_params"]["hello"], "world");
    }

    #[tokio::test]
    async fn event_stream_reaches_the_client_with_only_its_own_notifications() {
        for late in [false, true] {
            event_stream_reaches_the_client(late).await;
        }
    }

    /// The client gets exactly this stream's `active`, `event` and
    /// `terminated`, even when `terminated` arrives after the final result.
    /// `terminated` is the stream's last notification, so once it has arrived
    /// anything the bridge wrongly forwarded has arrived too.
    async fn event_stream_reaches_the_client(late: bool) {
        use rmcp::model::GetMeta as _;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let harness = wire_bridge().await;
            let mut received = harness._client_service.service().1.subscribe();
            let handle = harness
                .peer
                .send_cancellable_request(
                    ClientRequest::CustomRequest(CustomRequest::new(
                        "events/stream",
                        Some(if late {
                            json!({ "name": "build.finished", "lateTerminated": true })
                        } else {
                            json!({ "name": "build.finished" })
                        }),
                    )),
                    PeerRequestOptions::no_options(),
                )
                .await
                .unwrap();
            let stream_id = handle.id.clone();
            // rmcp decodes the bare final result as a task acknowledgement,
            // so compare it as JSON.
            let result = serde_json::to_value(handle.await_response().await.unwrap()).unwrap();
            assert_eq!(result["resultType"], "complete");
            assert_eq!(
                result["_meta"]["io.modelcontextprotocol/subscriptionId"],
                stream_id.clone().into_json_value()
            );

            let mut names = Vec::new();
            while !names
                .iter()
                .any(|(method, _): &(String, serde_json::Value)| {
                    method == "notifications/events/terminated"
                })
            {
                let notification = received.recv().await.unwrap();
                assert_eq!(
                    notification.get_meta().subscription_id(),
                    Some(stream_id.clone())
                );
                names.push((
                    notification.method.clone(),
                    notification.params.unwrap()["name"].clone(),
                ));
            }
            names.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(
                names,
                [
                    ("notifications/events/active".to_owned(), json!("")),
                    (
                        "notifications/events/event".to_owned(),
                        json!("build.finished")
                    ),
                    ("notifications/events/terminated".to_owned(), json!("")),
                ],
                "late={late}: the other stream's notification must not reach this client"
            );
        })
        .await
        .expect("the event stream finishes across both hops");
    }
}
