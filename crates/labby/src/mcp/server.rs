//! `LabMcpServer` — the MCP `ServerHandler` implementation.
//!
//! Extracted from `cli/serve.rs` so that both the stdio and HTTP transports
//! can share the same handler logic.

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use axum::http;
use dashmap::DashMap;
use labby_primitives::mcp::{
    MCP_RELAY_CANCELLATION_REQUEST_METHOD, MCP_RELAY_CANCELLATION_TOKEN_META_KEY,
};
// Not feature-gated: `mcp_extensions()` is unconditional so a build with one
// extension and not another still advertises the one it has.
use rmcp::model::ExtensionCapabilities;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CancelTaskParams,
    CancelledNotificationParam, CompleteRequestParams, CompleteResult, CustomRequest, CustomResult,
    DiscoverResult, GetPromptRequestParams, GetPromptResponse, GetTaskParams, GetTaskResult,
    InitializeRequestParams, InitializeResult, ListPromptsResult, ListResourceTemplatesResult,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
    ReadResourceRequestParams, ReadResourceResponse, RequestMetaObject, ServerCapabilities,
    ServerConfig, SubscriptionFilter, UpdateTaskParams,
};
use rmcp::service::{NotificationContext, RequestContext, SubscriptionContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use crate::access::AccessRuntime;
#[cfg(feature = "gateway")]
use crate::dispatch::gateway::manager::GatewayManager;
use crate::mcp::context::{
    actor_key_from_extensions, authorized_client_id_from_extensions, subject_from_extensions,
};
use crate::mcp::provenance;
use crate::mcp::route_scope::McpRouteScope;
use crate::mcp::runtime::McpRouteRuntime;
use crate::registry::ToolRegistry;

/// Process-global counter minting a unique `relay_session_id` per
/// `LabMcpServer` instance.
///
/// **The instance lifetime differs by transport, and the id inherits that.** On
/// stdio one `LabMcpServer` serves the whole process, so the id is genuinely
/// stable for the session. On streamable HTTP the service factory runs *per
/// POST* (rmcp `StreamableHttpService::handle_post` calls `get_service()` for
/// each request under the stateless mode Labby configures — see
/// `build_mcp_service`), so a fresh instance and a fresh id are minted per
/// request; all of them share one peer registry via `PeerNotifier`.
///
/// The id therefore binds a cached upstream relay connection to one downstream
/// agent without ever reusing it across agents — which holds on both
/// transports — but it must not be read as a stable per-connection session
/// identity on HTTP.
static RELAY_SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum ActiveRequestKey {
    Relay(String),
    Authenticated {
        scope: String,
        request_id: rmcp::model::RequestId,
    },
    Session {
        relay_session_id: u64,
        request_id: rmcp::model::RequestId,
    },
}

pub(crate) struct ActiveRequestCancellation {
    token: CancellationToken,
}

static ACTIVE_REQUEST_CANCELLATIONS: OnceLock<
    DashMap<ActiveRequestKey, Vec<Arc<ActiveRequestCancellation>>>,
> = OnceLock::new();

fn active_request_cancellations()
-> &'static DashMap<ActiveRequestKey, Vec<Arc<ActiveRequestCancellation>>> {
    ACTIVE_REQUEST_CANCELLATIONS.get_or_init(DashMap::new)
}

#[derive(serde::Deserialize)]
struct RelayCancellationNotification {
    token: String,
}

fn cancel_tracked_request_by_token(token: &str) -> bool {
    let key = ActiveRequestKey::Relay(token.to_string());
    let Some((_, cancellations)) = active_request_cancellations().remove(&key) else {
        return false;
    };
    for cancellation in cancellations {
        cancellation.token.cancel();
    }
    true
}

fn authenticated_cancellation_scope(extensions: &rmcp::model::Extensions) -> Option<String> {
    actor_key_from_extensions(extensions)
        .map(|actor| format!("actor:{actor}"))
        .or_else(|| subject_from_extensions(extensions).map(|subject| format!("subject:{subject}")))
}

fn cancellation_token_from_meta(meta: &rmcp::model::NotificationMetaObject) -> Option<&str> {
    meta.0
        .0
        .get(MCP_RELAY_CANCELLATION_TOKEN_META_KEY)
        .and_then(serde_json::Value::as_str)
}

/// Restore the canonical wire metadata that rmcp places on the request context,
/// while preserving metadata supplied by a direct typed-handler caller when the
/// context carries no metadata of its own.
fn restore_request_meta(
    typed: &mut Option<RequestMetaObject>,
    context: &RequestMetaObject,
    transport: &str,
) {
    if !context.0.0.is_empty() || typed.is_none() {
        *typed = Some(context.clone());
    }
    #[cfg(feature = "gateway")]
    if transport == super::in_process_peer::IN_PROCESS_TRANSPORT_LABEL {
        return;
    }
    #[cfg(not(feature = "gateway"))]
    let _ = transport;
    if let Some(meta) = typed {
        meta.0
            .0
            .remove(labby_runtime::caller_auth::CALLER_AUTH_META_KEY);
        meta.0
            .0
            .remove(labby_runtime::caller_auth::CALLER_UPSTREAM_SCOPE_META_KEY);
    }
}

fn request_cancellation_key(
    context: &RequestContext<RoleServer>,
    relay_session_id: u64,
) -> ActiveRequestKey {
    if let Some(token) = context
        .meta
        .0
        .0
        .get(MCP_RELAY_CANCELLATION_TOKEN_META_KEY)
        .and_then(serde_json::Value::as_str)
    {
        return ActiveRequestKey::Relay(token.to_string());
    }

    authenticated_cancellation_scope(&context.extensions).map_or_else(
        || ActiveRequestKey::Session {
            relay_session_id,
            request_id: context.id.clone(),
        },
        |scope| ActiveRequestKey::Authenticated {
            scope,
            request_id: context.id.clone(),
        },
    )
}

fn notification_cancellation_key(
    notification: &CancelledNotificationParam,
    context: &NotificationContext<RoleServer>,
    relay_session_id: u64,
) -> Option<ActiveRequestKey> {
    let token = notification
        .meta
        .as_ref()
        .and_then(cancellation_token_from_meta)
        .or_else(|| cancellation_token_from_meta(&context.meta))
        .or_else(|| {
            context
                .extensions
                .get::<rmcp::model::NotificationMetaObject>()
                .and_then(cancellation_token_from_meta)
        });
    if let Some(token) = token {
        return Some(ActiveRequestKey::Relay(token.to_string()));
    }

    let request_id = notification.request_id.as_ref()?;
    Some(
        authenticated_cancellation_scope(&context.extensions).map_or_else(
            || ActiveRequestKey::Session {
                relay_session_id,
                request_id: request_id.clone(),
            },
            |scope| ActiveRequestKey::Authenticated {
                scope,
                request_id: request_id.clone(),
            },
        ),
    )
}

/// Whether an MCP Task id names a Labby-owned, process-scoped Code Mode tool
/// task (`tool_tasks.rs`); any other id belongs to an upstream. `tasks/list`
/// is not served for Labby's own tasks.
fn is_tool_task(task_id: &str) -> bool {
    task_id.starts_with(crate::mcp::tool_tasks::TOOL_TASK_PREFIX)
}

#[derive(Clone)]
pub(crate) struct LabRequestCancellation(Arc<ActiveRequestCancellation>);

impl LabRequestCancellation {
    pub(crate) fn token(&self) -> CancellationToken {
        self.0.token.clone()
    }

    /// Cancellation owned by a background run rather than a tracked request.
    pub(crate) fn detached(token: CancellationToken) -> Self {
        Self(Arc::new(ActiveRequestCancellation { token }))
    }
}

struct ActiveRequestCancellationGuard {
    key: Option<ActiveRequestKey>,
    cancellation: Arc<ActiveRequestCancellation>,
}

impl ActiveRequestCancellationGuard {
    fn cancellation(&self) -> Arc<ActiveRequestCancellation> {
        Arc::clone(&self.cancellation)
    }
}

impl Drop for ActiveRequestCancellationGuard {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            active_request_cancellations().remove_if_mut(&key, |_, current| {
                current.retain(|candidate| !Arc::ptr_eq(candidate, &self.cancellation));
                current.is_empty()
            });
        }
    }
}

fn track_request_cancellation(
    context: &RequestContext<RoleServer>,
    relay_session_id: u64,
) -> ActiveRequestCancellationGuard {
    let key = request_cancellation_key(context, relay_session_id);
    let cancellation = Arc::new(ActiveRequestCancellation {
        token: context.ct.child_token(),
    });
    // Independent stateless clients authenticated as the same actor may reuse
    // the same JSON-RPC id concurrently. The fallback actor/id key cannot
    // distinguish those requests, so retain every registration and fail safe
    // by cancelling all matches. Private relay UUID tokens remain exact.
    active_request_cancellations()
        .entry(key.clone())
        .or_default()
        .push(Arc::clone(&cancellation));
    ActiveRequestCancellationGuard {
        key: Some(key),
        cancellation,
    }
}

fn cancel_tracked_request(
    notification: &CancelledNotificationParam,
    context: &NotificationContext<RoleServer>,
    relay_session_id: u64,
) -> bool {
    let key = notification_cancellation_key(notification, context, relay_session_id);
    let Some(key) = key else {
        return false;
    };
    let Some((_, cancellations)) = active_request_cancellations().remove(&key) else {
        return false;
    };
    for cancellation in cancellations {
        cancellation.token.cancel();
    }
    true
}

/// Mint the next unique relay-session id. Called once per `LabMcpServer`.
pub(crate) fn next_relay_session_id() -> u64 {
    RELAY_SESSION_COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Transports on which a missing `AuthContext` means "trusted local
/// operator" rather than "this hop carries no auth layer".
///
/// Owned here, beside the `transport_label` field it interprets, so the
/// policy has one home and does not depend on any feature-gated module.
/// Adding a transport is an explicit trust decision: an unlisted label
/// fails closed, and `requires_admin` builtin actions are refused on it.
/// See [`LabMcpServer::absent_auth_trust`].
/// `"test"` is used only by `#[cfg(test)]` server fixtures, so the suite
/// exercises the stdio branch; verify with `rg 'transport_label: "test"'`
/// before any production site adopts it.
pub(crate) const TRANSPORTS_TRUSTING_ABSENT_AUTH: &[&str] = &["stdio", "http", "test"];

const MAX_TOOL_CONTRACT_SUBJECTS: usize = 256;
const MAX_TOOL_CONTRACTS_PER_SUBJECT: usize = 8;

#[derive(Default)]
pub(crate) struct ToolContractBaselineStore {
    subjects: std::collections::HashMap<
        Option<String>,
        std::collections::VecDeque<crate::mcp::catalog::ToolCatalogSnapshot>,
    >,
    subject_order: std::collections::VecDeque<Option<String>>,
}

impl ToolContractBaselineStore {
    pub(crate) fn publish(
        &mut self,
        subject: Option<String>,
        snapshot: crate::mcp::catalog::ToolCatalogSnapshot,
    ) {
        if !self.subjects.contains_key(&subject) {
            while self.subjects.len() >= MAX_TOOL_CONTRACT_SUBJECTS {
                if let Some(evicted) = self.subject_order.pop_front() {
                    self.subjects.remove(&evicted);
                }
            }
            self.subject_order.push_back(subject.clone());
        }
        let candidates = self.subjects.entry(subject).or_default();
        while candidates.len() >= MAX_TOOL_CONTRACTS_PER_SUBJECT {
            candidates.pop_front();
        }
        candidates.push_back(snapshot);
    }

    /// Claim a baseline only when one unambiguous completed list exists for
    /// this subject. Stateless requests carry no conversation identifier; if
    /// concurrent conversations produced multiple candidates, returning None
    /// deliberately causes a conservative catch-up notification rather than
    /// attributing another conversation's list and missing a real change.
    pub(crate) fn claim_unambiguous(
        &mut self,
        subject: &Option<String>,
    ) -> Option<crate::mcp::catalog::ToolCatalogSnapshot> {
        let candidates = self.subjects.get_mut(subject)?;
        let claimed = if candidates.len() == 1 {
            candidates.pop_front()
        } else {
            candidates.clear();
            None
        };
        if candidates.is_empty() {
            self.subjects.remove(subject);
            self.subject_order.retain(|candidate| candidate != subject);
        }
        claimed
    }

    #[cfg(test)]
    pub(crate) fn candidate_count(&self, subject: &Option<String>) -> usize {
        self.subjects
            .get(subject)
            .map_or(0, std::collections::VecDeque::len)
    }
}

pub(crate) type ToolContractBaselines = Arc<RwLock<ToolContractBaselineStore>>;

/// MCP server handler — one tool per registered service.
#[derive(Clone)]
pub struct LabMcpServer {
    pub registry: Arc<ToolRegistry>,
    /// Process-scoped access-control lifecycle owner shared by every MCP
    /// handler on this route. Adapters must carry this exact allocation; they
    /// must not independently reopen access persistence or make policy
    /// decisions while constructing a request handler.
    #[allow(dead_code)] // Consumed by the next project-binding/enforcement wave.
    pub(crate) access_runtime: Arc<AccessRuntime>,
    /// Durable installation identity this process resolved at startup, shared
    /// verbatim with the HTTP surface. Installation-scoped administration is a
    /// property of the process, not of the transport, so both adapters must
    /// read the same binding instead of re-deriving one per surface.
    pub(crate) installation_id: Option<Arc<str>>,
    /// Process-owned File Stash runtime shared by every surface adapter.
    pub(crate) file_stash_runtime: Arc<crate::file_stash::FileStashRuntime>,
    /// Shared gateway manager used to resolve the current live upstream pool.
    #[cfg(feature = "gateway")]
    pub gateway_manager: Option<Arc<GatewayManager>>,
    /// Active subscription sinks for list-changed notifications.
    pub peers: crate::mcp::peers::PeerRegistry,
    /// Gateway-wide switch for the explicit Code Mode MCP App surface.
    pub(crate) code_mode_app_state: crate::mcp::catalog::CodeModeAppState,
    /// Complete tool contracts most recently published to callers of this MCP
    /// route, keyed by authenticated subject. Stateless HTTP constructs a new
    /// handler per request, so the factory shares this registry across those
    /// handlers. Partial pagination never advances a baseline.
    pub(crate) last_listed_tool_contract: ToolContractBaselines,
    /// Long-lived state shared by every request handler on this MCP route.
    /// Stateless HTTP creates a fresh handler per POST, so paginated live
    /// catalogs resume through this state instead of repeating upstream I/O.
    pub(crate) route_runtime: Arc<McpRouteRuntime>,
    /// Observed inbound MCP client registry — shared with `GatewayManager`
    /// via `with_client_registry` so `gateway.clients.list` can read it.
    #[cfg(feature = "gateway")]
    pub client_registry: labby_runtime::client_registry::ClientRegistryHandle,
    /// This route's transport, recorded verbatim into
    /// `ConnectedClient::transport` during discovery. One of `"stdio"`,
    /// `"http"`, `"in-process"` (built-in service peers), or `"test"`.
    pub(crate) transport_label: &'static str,
    /// Visibility and dispatch constraints for this MCP route.
    pub(crate) route_scope: McpRouteScope,
    /// Unique id for this handler's downstream relay scope. On stdio that is
    /// the connection lifetime; on stateless HTTP it is deliberately one POST,
    /// because the downstream peer dies with that response and must never be
    /// reused for a later interactive relay. The historical field name is kept
    /// to avoid a noisy mechanical rename.
    pub(crate) relay_session_id: u64,
    #[cfg(test)]
    pub(crate) code_mode_widget_callbacks_enabled_for_test: bool,
}

#[cfg(feature = "gateway")]
pub fn verify_upstream_subject_resolution_support() -> anyhow::Result<()> {
    let (parts, _) = http::Request::new(()).into_parts();
    let auth = labby_auth::auth_context::AuthContext {
        sub: "startup-self-test".to_string(),
        actor_key: None,
        scopes: Vec::new(),
        issuer: "https://lab.example.com".to_string(),
        via_session: false,
        csrf_token: None,
        email: None,
    };

    let mut extensions = rmcp::model::Extensions::new();
    let mut parts = parts;
    parts.extensions.insert(auth);
    extensions.insert(parts);

    if subject_from_extensions(&extensions) == Some("startup-self-test") {
        return Ok(());
    }

    anyhow::bail!(
        "rmcp subject extraction self-test failed: RequestContext.extensions did not yield \
         http::request::Parts/AuthContext. The current runtime expects rmcp 3 request \
         extension propagation. Wire the tokio::task_local fallback or pin \
         a compatible rmcp version before starting."
    );
}

/// Advertise the MCP Apps UI extension (`io.modelcontextprotocol/ui`, SEP-1865)
/// so hosts like Claude.ai know to render the Code Mode inspector widgets served
/// at `ui://lab/code-mode/{search,execute,history}`. The `mimeTypes` value mirrors
/// the MIME the widget resources are published with (`text/html;profile=mcp-app`).
#[cfg(feature = "gateway")]
fn mcp_apps_ui_extension() -> ExtensionCapabilities {
    let mut extensions = ExtensionCapabilities::new();
    let mut ui_ext = serde_json::Map::new();
    ui_ext.insert(
        "mimeTypes".to_string(),
        serde_json::json!([crate::mcp::handlers_resources::CODE_MODE_APP_MIME]),
    );
    extensions.insert("io.modelcontextprotocol/ui".to_string(), ui_ext);
    extensions
}

/// Extension capabilities advertised in `initialize`.
///
/// Deliberately not gated as a whole: each extension carries its own `cfg` so a
/// build that enables one and not another still advertises the one it has. The
/// previous whole-function gate meant a `--features skills` build without
/// `gateway` advertised no extensions block at all, and so could never announce
/// skills support.
fn mcp_extensions(directory_read: bool) -> ExtensionCapabilities {
    let _ = directory_read;
    let mut extensions = ExtensionCapabilities::new();
    #[cfg(feature = "gateway")]
    extensions.extend(mcp_apps_ui_extension());
    #[cfg(feature = "gateway")]
    extensions.insert(
        labby_gateway::upstream::pool::linked_wire::LINKED_EXTENSION_KEY.to_string(),
        super::linked_labby::extension_settings(),
    );
    // The MCP files extension is not listed here: Labby only passes targets
    // through, so it advertises it per route from the upstreams that do (see
    // `merge_upstream_extensions` and `files_extension::advertised_settings`).
    #[cfg(feature = "skills")]
    extensions.insert(
        labby_runtime::skills::wire::SKILLS_EXTENSION_KEY.to_string(),
        if directory_read {
            serde_json::Map::from_iter([("directoryRead".into(), serde_json::Value::Bool(true))])
        } else {
            serde_json::Map::new()
        },
    );
    extensions
}

/// Build the `ConnectedClient` record for `server/discover` — pulled out of
/// the `ServerHandler` impl so redaction can be unit tested directly against
/// a fabricated `Extensions`/`AuthContext` without standing up a full
/// `NotificationContext<RoleServer>`.
///
/// The redaction step is the whole point of this function existing
/// separately: `subject_from_extensions` returns the raw authenticated
/// subject, and it must never reach `labby_runtime::client_registry`
/// unredacted. `connected_at` is threaded in rather than read here so this
/// stays pure and testable (`jiff::Timestamp::now()` at the one real call
/// site in `discover`).
#[cfg(feature = "gateway")]
fn connected_client_from_discovery(
    client_info: Option<rmcp::model::Implementation>,
    extensions: &rmcp::model::Extensions,
    transport_label: &str,
    trust_forwarded_headers: bool,
    connected_at: String,
) -> labby_runtime::client_registry::ConnectedClient {
    let subject_tag = actor_key_from_extensions(extensions)
        .map(crate::mcp::context::redact_actor_key_for_logging)
        .filter(|value| !value.is_empty());
    labby_runtime::client_registry::ConnectedClient {
        subject_tag,
        authorized_client_id: authorized_client_id_from_extensions(extensions).map(str::to_owned),
        client_name: client_info.as_ref().map(|info| info.name.clone()),
        client_version: client_info.as_ref().map(|info| info.version.clone()),
        transport: transport_label.to_string(),
        connected_at,
        last_seen_at: None,
        observation_count: 1,
        network_origin: crate::mcp::context::network_origin_from_extensions(
            extensions,
            transport_label,
            trust_forwarded_headers,
        ),
        user_agent: crate::mcp::context::user_agent_from_extensions(extensions),
    }
}

impl LabMcpServer {
    /// What this server announces. `get_info` is what the SDK checks requests
    /// against, which is wider: see `resource_operations::open_directory_read`.
    #[allow(deprecated)]
    fn server_info(&self) -> ServerConfig {
        #[cfg(feature = "gateway")]
        let gateway_manager_configured = self.gateway_manager.is_some();
        #[cfg(not(feature = "gateway"))]
        let gateway_manager_configured = false;
        // Every MCP session initialize asks for this, so it is DEBUG: a
        // dashboard polling over fresh sessions logged it hundreds of times
        // an hour.
        tracing::debug!(
            surface = "mcp",
            service = "labby",
            action = "server.info",
            subsystem = "mcp_server",
            phase = "server.info",
            builtin_service_count = self.registry.services().len(),
            gateway_manager_configured,
            "advertising MCP server capabilities"
        );
        let builder = ServerCapabilities::builder()
            .enable_tools()
            .enable_tool_list_changed()
            .enable_resources()
            .enable_resources_list_changed()
            .enable_prompts()
            .enable_prompts_list_changed()
            .enable_completions();
        let builder = builder
            .enable_extensions_with(mcp_extensions({
                #[cfg(feature = "skills")]
                {
                    self.supports_skill_directories()
                }
                #[cfg(not(feature = "skills"))]
                {
                    false
                }
            }))
            .enable_tasks();
        let builder = if gateway_manager_configured || self.stash_changes_served() {
            builder.enable_resources_subscribe()
        } else {
            builder
        };
        #[cfg(feature = "gateway")]
        let mut capabilities = builder.build();
        #[cfg(feature = "gateway")]
        if self.events_visible() {
            // SEP-3415 advertises Events as an extension. The bare `events`
            // key predates the extension and stays for existing clients.
            capabilities
                .extensions
                .get_or_insert_with(Default::default)
                .insert(
                    super::agent_events::EVENTS_EXTENSION.to_owned(),
                    // Upstream event types come and go with their upstreams,
                    // so Labby announces `notifications/events/list_changed`.
                    serde_json::Map::from_iter([(
                        "listChanged".to_owned(),
                        serde_json::Value::Bool(true),
                    )]),
                );
            capabilities.extra.insert(
                "events".to_owned(),
                serde_json::Value::Object(Default::default()),
            );
        }
        #[cfg(not(feature = "gateway"))]
        let mut capabilities = builder.build();
        self.announce_extensions(&mut capabilities);
        #[cfg(feature = "gateway")]
        let channel = self.channel_enabled();
        #[cfg(feature = "gateway")]
        if channel {
            super::claude_channel::ChannelSession::advertise(&mut capabilities);
        }
        let mut info = ServerConfig::new(capabilities);
        // Title, description and website match Labby's Server Card, so a client
        // comparing the card with `server/discover` finds no contradiction.
        info.server_info = rmcp::model::Implementation::new("labby", env!("CARGO_PKG_VERSION"))
            .with_title(super::native_metadata::LABBY_TITLE)
            .with_description(super::native_metadata::LABBY_DESCRIPTION)
            .with_website_url(super::native_metadata::LABBY_REPOSITORY_URL)
            .with_icons(vec![super::native_metadata::server_icon()]);
        // A pointer, not skill content. It reaches clients that never parse the
        // capability map, which is the population most likely to miss an
        // extension entirely.
        #[cfg(feature = "skills")]
        {
            info.instructions = Some(
                "Labby exposes caller-visible Agent Skills through the MCP Skills extension (io.modelcontextprotocol/skills). Call `skills/list` to discover skills, `skills/get` with a `skill://` URI to inspect a skill, and `resources/read` with a manifest resource URI to read its content. Start with `skill://labby/using-labby/SKILL.md` for Labby usage guidance. If your MCP client cannot call Skills extension methods but can use Labby's `codemode` tool, use `codemode.listSkills()`, `codemode.getSkill(uri)`, and `codemode.readSkill(uri)` instead. The extension contract is at `lab://contracts/skills-extension`."
                    .to_string(),
            );
        }
        #[cfg(feature = "gateway")]
        if let Some(manager) = &self.gateway_manager {
            let instructions = info.instructions.get_or_insert_with(String::new);
            let snapshot = manager.code_mode_config_snapshot();
            let read_tool_enabled = snapshot
                .as_ref()
                .is_none_or(|config| config.read_tool_enabled);
            let (read_hint, read_artifact_note) = if read_tool_enabled {
                (
                    "Use codemode_read for inspection and codemode for authorized changes.",
                    " writeArtifact is unavailable on codemode_read.",
                )
            } else {
                (
                    "Use codemode for both inspection and authorized changes.",
                    "",
                )
            };
            instructions.push_str(&format!("\n\nCode Mode is a gateway to connected tools, skills, resources, prompts, subagents, and reusable snippets. Search by intent before assuming a capability is unavailable. Load using-codemode and using-snippets when relevant. Use returned IDs, helpers, and schemas; never guess parameters. Discovery, description, and execution can share one run when the script can construct valid arguments from discovered metadata.\n\nBatch independent calls with codemode.batch(), with bounded concurrency; await dependencies in order. {read_hint} Process large intermediate data inside the sandbox and return only useful summaries, coverage, pagination, and errors. JavaScript state does not persist between executions.\n\nDiscover upstream resources with codemode.listResources(upstream), then codemode.readResource(uri), preserving returned URIs. Parse, filter, and aggregate resources inside the sandbox. Unscoped admin/trusted-local callers can discover Labby operator resources with codemode.listResources('labby'): gateway servers, status, limits, and capability overview.\n\nPersist large string outputs with writeArtifact(relativePath, content, {{contentType}}). Keep its receipt. Authenticated writes return artifact_id; use codemode.readArtifact(id), codemode.artifactInfo(id), and codemode.listArtifacts({{limit, cursor}}) in later runs. Artifacts belong to their creating caller and scope and are subject to retention; anonymous writes are not enrolled for retrieval. Pass an artifact_id or a File Stash file ID where a tool takes a file ({{artifact: id}} or {{stash: id}}); where it takes the contents as a string, add as: \"base64\" or \"text\". Files a tool returns come back saved as artifacts.{read_artifact_note}\n\nAvailability does not grant permission. Follow the user's scope. Inspect recovery guidance and side_effects before retrying; a timeout does not undo writes. Verify uncertain outcomes before repeating mutations. Keep secrets out of logs, outputs, and artifacts."));
            if let Some(config) = &snapshot {
                let storage = labby_codemode::effective_storage_limits();
                instructions.push_str(&format!("\n\nCurrent Code Mode limits: {} milliseconds per run, {} upstream calls, {} response bytes and approximately {} response tokens for the complete envelope. Limits are ceilings, not targets. Individual tool results, snippets, and artifacts have separate budgets. Unscoped admin/trusted-local callers can read lab://gateway/limits for current effective settings.", config.timeout_ms, storage["max_calls_per_run"], config.max_response_bytes, config.max_response_tokens));
            } else {
                instructions.push_str("\n\nCurrent limits are available to unscoped admin/trusted-local callers at lab://gateway/limits; the configuration is being updated, so no numeric snapshot is advertised.");
            }
        }
        #[cfg(feature = "gateway")]
        if channel {
            super::claude_channel::ChannelSession::add_instructions(
                &mut info.instructions,
                self.route_runtime.local_messages.is_some(),
            );
        }
        info
    }
}

#[cfg(feature = "gateway")]
impl LabMcpServer {
    #[cfg(feature = "gateway")]
    pub(crate) async fn finish_stateless_relay_session(&self) {
        if self.transport_label == "http"
            && let Some(pool) = self.current_upstream_pool().await
        {
            pool.finish_stateless_relay_session(self.relay_session_id)
                .await;
        }
    }

    fn channel_enabled(&self) -> bool {
        self.transport_label == "stdio"
            && self.gateway_manager.is_some()
            && self.route_runtime.claude_channel.is_some()
    }

    fn add_inbox_binding(&self, context: &RequestContext<RoleServer>, info: &mut ServerConfig) {
        let auth = super::context::auth_context_from_extensions(&context.extensions);
        if self.transport_label == "http"
            && self.route_scope.is_root()
            && auth.is_some_and(|auth| !auth.via_session)
            && super::context::tool_execute_scope_allowed(auth)
            && super::context::verified_identity_from_extensions(&context.extensions).is_some()
            && let Some(installation) = &self.installation_id
            && let Some(binding) = self
                .route_runtime
                .code_mode_notifications
                .bridge_binding(installation)
        {
            info.meta.get_or_insert_default().insert(
                super::claude_channel::BRIDGE_BINDING_META.to_owned(),
                serde_json::Value::String(binding),
            );
        }
    }

    async fn observe_client(&self, context: &RequestContext<RoleServer>) {
        let actor_key = actor_key_from_extensions(&context.extensions);
        let scope_key = actor_key.map(|key| format!("actor:{key}")).or_else(|| {
            (self.transport_label != "http")
                .then(|| format!("connection:{}", self.relay_session_id))
        });
        let client = connected_client_from_discovery(
            context.client_info(),
            &context.extensions,
            self.transport_label,
            self.route_runtime.trust_forwarded_headers(),
            jiff::Timestamp::now().to_string(),
        );
        self.client_registry.observe(client, scope_key).await;
    }
}

/// Strip capabilities a legacy (pre-2026-07-28) session cannot actually use.
///
/// A legacy session hears about catalog changes and resource updates only on
/// the session itself: `notifications/*/list_changed` and
/// `notifications/resources/updated` pushed to its peer, with resource
/// interest declared through the deprecated `resources/subscribe` RPC. rmcp
/// gates `subscriptions/listen` to modern sessions.
///
/// That needs a persistent bidirectional session (`persistent_peer`): stdio,
/// where `on_initialized` registers the session's own peer for fanout and
/// `subscribe`/`unsubscribe` maintain its resource set. Labby's HTTP transport
/// is deliberately stateless (`NeverSessionManager`, no `Mcp-Session-Id`, no
/// `GET` stream): each POST is a one-shot peer that dies with its response, so
/// nothing can ever be pushed to a legacy HTTP client. Advertising
/// `listChanged` or `resources.subscribe` to it would promise something that
/// cannot work, so both are withheld there.
///
/// `get_info` must keep every flag set, because modern sessions negotiate
/// through it and rmcp intersects a client's requested `SubscriptionFilter`
/// against it (`SubscriptionFilter::supported_by`) — clearing it there would
/// silence modern subscriptions, including the gateway's own upstream
/// negotiation.
///
/// Extracted from `initialize` so it can be unit tested against a fabricated
/// `ServerConfig` without standing up a gateway manager (the subscribe flag is
/// gateway-conditional in `get_info`).
pub(crate) fn withhold_legacy_unusable_capabilities(
    info: &mut ServerConfig,
    persistent_peer: bool,
) {
    if persistent_peer {
        return;
    }
    if let Some(resources) = info.capabilities.resources.as_mut() {
        resources.subscribe = None;
        resources.list_changed = None;
    }
    if let Some(tools) = info.capabilities.tools.as_mut() {
        tools.list_changed = None;
    }
    if let Some(prompts) = info.capabilities.prompts.as_mut() {
        prompts.list_changed = None;
    }
    // `notifications/events/list_changed` is pushed like the other change
    // notices, and a stateless legacy HTTP session has no channel to carry it.
    #[cfg(feature = "gateway")]
    if let Some(events) = info
        .capabilities
        .extensions
        .as_mut()
        .and_then(|extensions| extensions.get_mut(super::agent_events::EVENTS_EXTENSION))
    {
        events.remove("listChanged");
    }
}

impl ServerHandler for LabMcpServer {
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        #[cfg(feature = "gateway")]
        if self.channel_enabled() {
            return Cow::Borrowed(super::claude_channel::protocol_versions());
        }
        Cow::Borrowed(ProtocolVersion::KNOWN_VERSIONS)
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        let caller_view = self.for_caller(&context.extensions).await;
        tracing::warn!(
            surface = "mcp",
            service = "labby",
            action = "lifecycle.compat_legacy_initialize",
            subsystem = "mcp_server",
            requested_protocol_version = %request.protocol_version,
            client_name = %request.client_info.name,
            client_version = %request.client_info.version,
            "adapting legacy MCP initialize lifecycle to the stateless server"
        );
        context.peer.set_peer_info(request.clone());
        #[cfg(feature = "gateway")]
        self.observe_client(&context).await;
        let mut info = self.server_info();
        #[cfg(feature = "gateway")]
        self.add_inbox_binding(&context, &mut info);
        #[cfg(feature = "gateway")]
        caller_view
            .merge_upstream_extensions(&mut info.capabilities, &context)
            .await;
        // RMCP adapts subsequent request validation and wire behavior from the
        // negotiated peer version. Echo the requested version because every
        // SDK-known historical version is explicitly declared above.
        info.protocol_version = request.protocol_version;
        // This is the only legacy entry point — modern clients negotiate via
        // `discover`, which returns `get_info()` untouched — so it is also the
        // only place a capability can be withheld from legacy sessions alone.
        withhold_legacy_unusable_capabilities(
            &mut info,
            self.legacy_sessions_have_persistent_peer(),
        );
        Ok(info)
    }

    fn get_info(&self) -> ServerConfig {
        let mut info = self.server_info();
        super::resource_operations::open_directory_read(&mut info.capabilities);
        info
    }

    async fn on_initialized(&self, _context: NotificationContext<RoleServer>) {
        let caller_view = self.for_caller(&_context.extensions).await;
        tracing::info!("client initialized");
        caller_view.register_legacy_peer(&_context).await;
        #[cfg(feature = "gateway")]
        if self.transport_label == "stdio"
            && _context.peer.peer_info().is_some()
            && let Some(channel) = &self.route_runtime.claude_channel
        {
            channel.initialized();
        }
    }

    async fn on_cancelled(
        &self,
        notification: CancelledNotificationParam,
        context: NotificationContext<RoleServer>,
    ) {
        let request_id = notification.request_id.clone();
        let correlated = cancel_tracked_request(&notification, &context, self.relay_session_id);
        tracing::debug!(
            surface = "mcp",
            service = "labby",
            action = "request.cancel",
            ?request_id,
            correlated,
            "processed MCP cancellation notification"
        );
    }

    #[cfg(feature = "skills")]
    fn list_skills(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<rmcp::model::ListSkillsResult, ErrorData>> + Send {
        // Keep the SDK shared request-dispatch frame bounded, like get_prompt.
        Box::pin(async move {
            let caller_view = self.for_caller(&context.extensions).await;
            let params = request
                .map(serde_json::to_value)
                .transpose()
                .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
            let result = caller_view
                .handle_skills_request(
                    &CustomRequest::new(labby_runtime::skills::wire::SKILLS_LIST_METHOD, params),
                    &context,
                )
                .await?;
            super::skills::native_skills_result(result)
        })
    }

    #[cfg(feature = "skills")]
    fn get_skill(
        &self,
        request: rmcp::model::GetSkillRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<rmcp::model::GetSkillResult, ErrorData>> + Send {
        // Keep the SDK shared request-dispatch frame bounded, like get_prompt.
        Box::pin(async move {
            let caller_view = self.for_caller(&context.extensions).await;
            let params = serde_json::to_value(request)
                .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
            let result = caller_view
                .handle_skills_request(
                    &CustomRequest::new(
                        labby_runtime::skills::wire::SKILLS_GET_METHOD,
                        Some(params),
                    ),
                    &context,
                )
                .await?;
            super::skills::native_skills_result(result)
        })
    }

    #[cfg(feature = "skills")]
    fn read_resource_directory(
        &self,
        request: rmcp::model::ReadResourceDirectoryRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<rmcp::model::ReadResourceDirectoryResult, ErrorData>> + Send
    {
        // Keep the SDK shared request-dispatch frame bounded, like get_prompt.
        Box::pin(async move {
            let caller_view = self.for_caller(&context.extensions).await;
            let params = serde_json::to_value(request)
                .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
            if let Some(listed) = caller_view.list_resource_directory(&params, &context).await {
                return super::skills::native_skills_result(listed?);
            }
            let result = caller_view
                .handle_skill_directory_request(
                    &CustomRequest::new(
                        labby_runtime::skills::wire::RESOURCES_DIRECTORY_READ_METHOD,
                        Some(params),
                    ),
                    &context,
                )
                .await?;
            super::skills::native_skills_result(result)
        })
    }

    fn on_custom_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<CustomResult, ErrorData>> + Send {
        // The compatibility path also participates in the SDK dispatcher frame.
        Box::pin(async move {
            let caller_view = self.for_caller(&context.extensions).await;
            #[cfg(not(feature = "skills"))]
            let _ = &context;

            // `context` is threaded rather than ignored: the skills methods below
            // are scope-gated, and once proxied skills land they route per OAuth
            // subject. A context-blind custom-request handler is how the in-process
            // peer ended up trusting every caller (lab-m01gl) — do not reintroduce
            // that shape here.
            #[cfg(feature = "skills")]
            if matches!(
                request.method.as_str(),
                labby_runtime::skills::wire::SKILLS_LIST_METHOD
                    | labby_runtime::skills::wire::SKILLS_GET_METHOD
            ) {
                return caller_view.handle_skills_request(&request, &context).await;
            }

            #[cfg(feature = "skills")]
            if request.method == labby_runtime::skills::wire::RESOURCES_DIRECTORY_READ_METHOD {
                if let Some(params) = &request.params
                    && let Some(listed) =
                        caller_view.list_resource_directory(params, &context).await
                {
                    return listed;
                }
                return caller_view
                    .handle_skill_directory_request(&request, &context)
                    .await;
            }

            #[cfg(feature = "gateway")]
            if super::agent_events::is_method(&request.method) {
                return caller_view.handle_event_request(request, &context).await;
            }

            #[cfg(feature = "gateway")]
            if request.method == labby_gateway::upstream::pool::linked_wire::LINKED_LIST_METHOD {
                return caller_view.handle_linked_list(&request, &context).await;
            }

            if let Some(own) = caller_view
                .handle_extension_request(&request, &context)
                .await
            {
                return own;
            }

            if request.method != MCP_RELAY_CANCELLATION_REQUEST_METHOD {
                // Methods Labby does not own may belong to an extension an
                // exposed upstream declared; Labby-owned methods above keep
                // precedence.
                #[cfg(feature = "gateway")]
                if let Some(routed) = caller_view
                    .route_extension_request(request.clone(), &context)
                    .await
                {
                    // A stateless HTTP request's relay connection cannot
                    // serve another request; close it like call_tool does.
                    self.finish_stateless_relay_session().await;
                    return routed;
                }
                return Err(ErrorData::new(
                    rmcp::model::ErrorCode::METHOD_NOT_FOUND,
                    request.method,
                    None,
                ));
            }

            let params = request
                .params_as::<RelayCancellationNotification>()
                .map_err(|error| ErrorData::invalid_params(error.to_string(), None))?
                .ok_or_else(|| {
                    ErrorData::invalid_params(
                        "Labby relay cancellation request omitted params",
                        None,
                    )
                })?;
            let correlated = cancel_tracked_request_by_token(&params.token);
            Ok(CustomResult::new(serde_json::json!({
                "cancelled": correlated,
            })))
        })
    }

    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        let caller_view = self.for_caller(&context.extensions).await;
        #[cfg(feature = "gateway")]
        self.observe_client(&context).await;

        #[allow(unused_mut)]
        let mut info = self.server_info();
        #[cfg(feature = "gateway")]
        self.add_inbox_binding(&context, &mut info);
        let mut result =
            DiscoverResult::from_server_info(self.supported_protocol_versions().into_owned(), info);
        #[cfg(feature = "skills")]
        {
            result
                .capabilities
                .extensions
                .get_or_insert_with(ExtensionCapabilities::new)
                .extend(mcp_extensions(caller_view.supports_skill_directories()));
            // Route and configuration can change; do not share or retain the
            // optional namespace guarantee across authorization contexts.
            result.ttl_ms = 0;
            result.cache_scope = CacheScope::Private;
        }
        // Upstream extension keys depend on the caller's route and on which
        // upstreams are connected now; never let a client reuse them.
        #[cfg(feature = "gateway")]
        if caller_view
            .merge_upstream_extensions(&mut result.capabilities, &context)
            .await
        {
            result.ttl_ms = 0;
            result.cache_scope = CacheScope::Private;
        }
        Ok(result)
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        let mut accepted = requested.clone();
        // Labby itself honors SEP-3415's `eventsListChanged`, where it
        // advertises Events. Fields it doesn't know go to connected servers.
        #[cfg(feature = "gateway")]
        {
            let events = self.events_visible();
            let passed_on = self.accepted_extension_fields(requested);
            accepted.extensions.retain(|key, _| {
                (events && key == super::agent_events::EVENTS_LIST_CHANGED_FILTER)
                    || passed_on.contains(key)
            });
        }
        #[cfg(not(feature = "gateway"))]
        accepted.extensions.clear();
        #[cfg(feature = "gateway")]
        let deliverable = self
            .gateway_manager
            .as_ref()
            .and_then(|manager| manager.current_pool_sync())
            .map(|pool| pool.subscribable_resource_uris_snapshot())
            .unwrap_or_default();
        let mut stash_files = 0;
        accepted.resource_subscriptions = requested
            .resource_subscriptions
            .as_ref()
            .map(|uris| {
                uris.iter()
                    .filter(|uri| {
                        #[cfg(feature = "gateway")]
                        if self.resource_uri_deliverable(uri, &deliverable) {
                            return true;
                        }
                        self.take_stash_uri(uri, &mut stash_files)
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .filter(|uris| !uris.is_empty());
        Some(accepted)
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        let caller_view = self.for_caller(&context.request_context().extensions).await;
        // Seed from the contract this session actually completed through
        // `tools/list`, never from a fresh live-state sample. Re-sampling here
        // loses the list(A) -> mutate(B) -> subscribe race by treating B as if
        // the client had already received it. `None` is intentionally stale:
        // a client that subscribed before finishing pagination is owed the next
        // relevant list-changed signal.
        let contract = caller_view.peer_contract_for_request(context.request_context());
        let last_contract = if self.transport_label == "http" {
            // Each stateless HTTP request gets a fresh handler and MCP peer.
            // Neither the authenticated subject nor anonymous `None` proves
            // that this listen belongs to an earlier tools/list request. An
            // abandoned request could otherwise suppress a real catch-up for
            // a later conversation. Without transport-provided correlation,
            // fail conservative and make the subscription catch up.
            None
        } else {
            let subject_key = self
                .request_subject(context.request_context())
                .map(str::to_owned);
            self.last_listed_tool_contract
                .write()
                .await
                .claim_unambiguous(&subject_key)
        };
        let route_scope_label = self.route_scope.label();
        let pruned_peer_count = crate::mcp::peers::prune_closed_peers(&self.peers).await;
        let mut peers = self.peers.write().await;
        const MAX_SUBSCRIPTIONS_PER_OWNER: usize = 8;
        let owner = self
            .request_subject(context.request_context())
            .map(str::to_owned);
        if peers.len() >= labby_runtime::client_registry::MAX_CLIENTS
            || peers
                .iter()
                .filter(|peer| peer.subscription_owner == owner)
                .count()
                >= MAX_SUBSCRIPTIONS_PER_OWNER
        {
            return Err(super::agent_error::internal(
                "rate_limited",
                "Notification subscription limit reached. Close an existing subscription before retrying.",
                None,
                &labby_runtime::agent_error::AgentErrorContext::for_service_action(
                    "labby",
                    "subscriptions/listen",
                ),
            ));
        }
        let mut registered = crate::mcp::peers::RegisteredPeer::from_subscription(
            context.sink().clone(),
            context.request_context().ct.clone(),
            owner,
            contract,
            last_contract,
        );
        registered.listener_capabilities = Arc::new(
            context
                .request_context()
                .client_capabilities()
                .unwrap_or_default(),
        );
        let registration_id = registered.registration_id;
        peers.push(registered.clone());
        tracing::info!(
            surface = "mcp",
            service = "peers",
            action = "peer.connect",
            subsystem = "mcp_server",
            phase = "subscription.listen",
            peer_count = peers.len(),
            pruned_peer_count,
            route_scope = route_scope_label,
            "mcp notification subscription connected"
        );
        drop(peers);
        let stash = caller_view.listen_to_stash(context.request_context(), &registered.target);

        // rmcp acknowledges subscriptions before invoking this handler. Replay
        // any matching resource-update edge events journaled during that gap,
        // now that the peer is visible to normal live fanout.
        crate::mcp::catalog_notifications::catch_up_resource_updates(&self.peers, &registered)
            .await;
        crate::mcp::catalog_notifications::catch_up_tool_contract(&self.peers, registration_id)
            .await;
        #[cfg(feature = "gateway")]
        super::agent_events::catch_up_events_list_change(&self.peers, &registered).await;

        if let Some(work) = context
            .request_context()
            .extensions
            .get::<http::request::Parts>()
            .and_then(|parts| {
                parts
                    .extensions
                    .get::<crate::http_connections::RequestWork>()
            })
        {
            work.only_listens();
        }
        let stopping = &self.peers.stopping;
        #[cfg(feature = "gateway")]
        let notices = Box::pin(caller_view.relay_extension_notices(&context));
        #[cfg(not(feature = "gateway"))]
        let notices = std::future::pending::<()>();
        tokio::select! {
            () = context.cancelled() => {}
            () = stopping.cancelled() => {}
            () = crate::mcp::file_stash::tell_stash_changes(stash, &registered.target) => {}
            () = notices => {}
        }
        #[cfg(feature = "gateway")]
        self.finish_stateless_relay_session().await;

        let mut peers = self.peers.write().await;
        peers.retain(|registered| registered.registration_id != registration_id);
        tracing::info!(
            surface = "mcp",
            service = "peers",
            action = "peer.disconnect",
            subsystem = "mcp_server",
            phase = "subscription.closed",
            peer_count = peers.len(),
            route_scope = route_scope_label,
            "mcp notification subscription disconnected"
        );
        Ok(())
    }

    #[allow(deprecated)]
    async fn subscribe(
        &self,
        request: rmcp::model::SubscribeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let caller_view = self.for_caller(&context.extensions).await;
        let target = self
            .legacy_peer_target()
            .await
            .ok_or_else(ErrorData::method_not_found::<rmcp::model::SubscribeRequestMethod>)?;
        if !caller_view.resource_uri_subscribable(&request.uri) {
            return Err(super::agent_error::invalid_params(
                "invalid_param",
                format!(
                    "Resource `{}` cannot be subscribed on this route: no upstream visible here delivers updates for it.",
                    request.uri
                ),
                None,
                &labby_runtime::agent_error::AgentErrorContext::for_service_action(
                    "labby",
                    "resources/subscribe",
                ),
            ));
        }
        target.subscribe_resource(&request.uri);
        Ok(())
    }

    #[allow(deprecated)]
    async fn unsubscribe(
        &self,
        request: rmcp::model::UnsubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let target = self
            .legacy_peer_target()
            .await
            .ok_or_else(ErrorData::method_not_found::<rmcp::model::UnsubscribeRequestMethod>)?;
        target.unsubscribe_resource(&request.uri);
        Ok(())
    }

    fn complete(
        &self,
        mut request: CompleteRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<CompleteResult, ErrorData>> + Send {
        Box::pin(async move {
            let caller_view = self.for_caller(&context.extensions).await;
            #[cfg(feature = "gateway")]
            self.observe_client(&context).await;
            restore_request_meta(&mut request.meta, &context.meta, self.transport_label);
            let cancel = context.ct.clone();
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(crate::mcp::agent_error::internal(
                    "cancelled",
                    "Completion cancelled",
                    None,
                    &labby_runtime::agent_error::AgentErrorContext::for_service_action("labby", "completion.complete"),
                )),
                result = caller_view.complete_impl(request, context) => result.map(provenance::stamp_complete_result),
            }
        })
    }

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let caller_view = self.for_caller(&context.extensions).await;
        #[cfg(feature = "gateway")]
        self.observe_client(&context).await;
        Ok(provenance::stamp_list_prompts_result(
            Box::pin(caller_view.list_prompts_impl(request, context)).await?,
        ))
    }

    fn get_prompt(
        &self,
        mut request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<GetPromptResponse, ErrorData>> + Send {
        // Bound the SDK's shared request-dispatch frame, including discovery
        // requests which never execute this branch.
        Box::pin(async move {
            let caller_view = self.for_caller(&context.extensions).await;
            let caller_view = &*caller_view;
            #[cfg(feature = "gateway")]
            self.observe_client(&context).await;
            restore_request_meta(&mut request.meta, &context.meta, self.transport_label);
            super::legacy_input::advertise_declared_capabilities_in(&mut request.meta, &context);
            let first = labby_runtime::usage_actor::scope_attributed(
                self.request_usage_attribution(&context),
                caller_view.get_prompt_impl(request.clone(), context.clone()),
            )
            .await;
            let result = match first {
                Ok(first) => {
                    super::legacy_input::drive_legacy_input_rounds(
                        &context,
                        self.legacy_input_timeout(&context).await,
                        "prompts/get",
                        first,
                        |responses, state| {
                            let mut retry = request.clone();
                            retry.input_responses = Some(responses);
                            retry.request_state = state;
                            let context = context.clone();
                            let attribution = self.request_usage_attribution(&context);
                            async move {
                                labby_runtime::usage_actor::scope_attributed(
                                    attribution,
                                    caller_view.get_prompt_impl(retry, context),
                                )
                                .await
                            }
                        },
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            #[cfg(feature = "gateway")]
            self.finish_stateless_relay_session().await;
            result.map(provenance::stamp_get_prompt_response)
        })
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let caller_view = self.for_caller(&context.extensions).await;
        #[cfg(feature = "gateway")]
        self.observe_client(&context).await;
        Ok(provenance::stamp_list_resources_result(
            Box::pin(caller_view.list_resources_impl(request, context)).await?,
        ))
    }

    async fn list_resource_templates(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        let caller_view = self.for_caller(&context.extensions).await;
        #[cfg(feature = "gateway")]
        self.observe_client(&context).await;
        Ok(provenance::stamp_list_resource_templates_result(
            Box::pin(caller_view.list_resource_templates_impl(request, context)).await?,
        ))
    }

    fn read_resource(
        &self,
        mut request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ReadResourceResponse, ErrorData>> + Send {
        Box::pin(async move {
            let caller_view = self.for_caller(&context.extensions).await;
            let caller_view = &*caller_view;
            #[cfg(feature = "gateway")]
            self.observe_client(&context).await;
            restore_request_meta(&mut request.meta, &context.meta, self.transport_label);
            super::legacy_input::advertise_declared_capabilities_in(&mut request.meta, &context);
            let ttl_ms = match request.uri.as_str() {
                super::handlers_resources::AGENT_ERROR_CONTRACT_URI
                | super::handlers_resources::CODE_MODE_CALL_ERROR_CONTRACT_URI => 60_000,
                #[cfg(feature = "skills")]
                super::handlers_resources::SKILLS_EXTENSION_CONTRACT_URI => 60_000,
                _ => 0,
            };
            let first = labby_runtime::usage_actor::scope_attributed(
                self.request_usage_attribution(&context),
                // The native SDK response types enlarge this future. Keep the
                // attribution wrappers from storing another full copy on stack.
                Box::pin(caller_view.read_resource_impl(request.clone(), context.clone())),
            )
            .await;
            let response = match first {
                Ok(first) => {
                    Box::pin(super::legacy_input::drive_legacy_input_rounds(
                        &context,
                        self.legacy_input_timeout(&context).await,
                        "resources/read",
                        first,
                        |responses, state| {
                            let mut retry = request.clone();
                            retry.input_responses = Some(responses);
                            retry.request_state = state;
                            let context = context.clone();
                            let attribution = self.request_usage_attribution(&context);
                            async move {
                                labby_runtime::usage_actor::scope_attributed(
                                    attribution,
                                    Box::pin(caller_view.read_resource_impl(retry, context)),
                                )
                                .await
                            }
                        },
                    ))
                    .await
                }
                Err(error) => Err(error),
            };
            #[cfg(feature = "gateway")]
            self.finish_stateless_relay_session().await;
            let response = match response? {
                ReadResourceResponse::Complete(result) => {
                    super::cache_hints::with_read_hints(result, &request, ttl_ms).into()
                }
                incomplete => incomplete,
            };
            Ok(provenance::stamp_read_resource_response(response))
        })
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let caller_view = self.for_caller(&context.extensions).await;
        #[cfg(feature = "gateway")]
        self.observe_client(&context).await;
        // rmcp holds the largest handler future in the stack frame that serves
        // every request, so the list handlers and the task calls below are boxed.
        Ok(provenance::stamp_list_tools_result(
            Box::pin(caller_view.list_tools_impl(request, context)).await?,
        ))
    }

    async fn call_tool(
        &self,
        mut request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let caller_view = self.for_caller(&context.extensions).await;
        let caller_view = &*caller_view;
        #[cfg(feature = "proxy-testkit")]
        if crate::mcp::context::verified_identity_from_extensions(&context.extensions).is_none()
            && let Some(identity) = crate::testkit::local_stdio_fixture_identity(
                &self.access_runtime,
                self.transport_label,
                std::env::var_os("LABBY_E2E_BOOTSTRAP_STATIC_OWNER").as_deref()
                    == Some(std::ffi::OsStr::new("1")),
            )
            .await
        {
            context.extensions.insert(identity);
        }
        #[cfg(feature = "gateway")]
        self.observe_client(&context).await;
        let cancellation_guard = track_request_cancellation(&context, self.relay_session_id);
        context
            .extensions
            .insert(LabRequestCancellation(cancellation_guard.cancellation()));
        // rmcp keeps deserialized wire metadata in RequestContext.extensions/meta
        // and intentionally leaves the typed params field empty. Restore the
        // canonical metadata before handing the envelope to proxy routing.
        restore_request_meta(&mut request.meta, &context.meta, self.transport_label);
        super::legacy_input::advertise_declared_capabilities_in(&mut request.meta, &context);
        // Keep the full product-dispatch future off rmcp's transport worker
        // stack. In a multi-hop relay, nested Labby servers otherwise poll the
        // all-features dispatch state on Tokio's bounded worker stack and can
        // overflow it as new in-process services enlarge that state machine.
        let client_binding =
            crate::dispatch::setup::client_evidence::binding_from_extensions(&context.extensions);
        let first = labby_runtime::usage_actor::scope_attributed(
            self.request_usage_attribution(&context),
            caller_view.boxed_call_tool_response_impl(request.clone(), context.clone()),
        )
        .await;
        // A legacy session cannot read `input_required`: answer it on the
        // session with legacy requests and retry (see `legacy_input`).
        let result = match first {
            Ok(first) => {
                Box::pin(super::legacy_input::drive_legacy_input_rounds(
                    &context,
                    self.legacy_input_timeout(&context).await,
                    "tools/call",
                    first,
                    |responses, state| {
                        let mut retry = request.clone();
                        retry.input_responses = Some(responses);
                        retry.request_state = state;
                        let context = context.clone();
                        let attribution = self.request_usage_attribution(&context);
                        async move {
                            labby_runtime::usage_actor::scope_attributed(
                                attribution,
                                caller_view.boxed_call_tool_response_impl(retry, context),
                            )
                            .await
                        }
                    },
                ))
                .await
            }
            Err(error) => Err(error),
        };
        #[cfg(feature = "gateway")]
        self.finish_stateless_relay_session().await;
        let result = result?;
        crate::dispatch::setup::client_evidence::record_completed_tool(
            &self.access_runtime,
            client_binding,
            &result,
        )
        .await;
        Ok(provenance::stamp_call_tool_response(result))
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        let caller_view = self.for_caller(&context.extensions).await;
        if is_tool_task(&request.task_id) {
            return self
                .get_tool_task(&request.task_id, &context)
                .map(provenance::stamp_get_task_result);
        }
        #[cfg(feature = "gateway")]
        let cancellation_guard = track_request_cancellation(&context, self.relay_session_id);
        #[cfg(feature = "gateway")]
        if let Some(pool) = self.current_upstream_pool().await {
            let mut result = Box::pin(pool.get_task_routed_typed(
                request,
                self.request_subject(&context),
                &caller_view.route_scope.task_authorization(),
                context.peer.clone(),
                labby_gateway::upstream::pool::TaskCallContext {
                    capabilities: crate::mcp::context::forwardable_client_capabilities(Some(
                        &context.meta,
                    )),
                    cancellation: cancellation_guard.cancellation().token.clone(),
                },
            ))
            .await
            .map_err(labby_gateway::upstream::pool::task_route_protocol_error)?;
            if let rmcp::model::TaskPayload::InputRequired { input_requests } =
                &mut result.task.payload
            {
                input_requests
                    .values_mut()
                    .for_each(labby_gateway::upstream::pool::drop_approval_mark);
                super::legacy_input::refuse_undeclared_questions(
                    &context,
                    "tasks/get",
                    input_requests,
                )?;
            }
            return Ok(provenance::stamp_get_task_result(result));
        }
        Err(ErrorData::invalid_params("task not found", None))
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let caller_view = self.for_caller(&context.extensions).await;
        if is_tool_task(&request.task_id) {
            return self.update_tool_task(
                &request.task_id,
                request.input_responses.clone(),
                &context,
            );
        }
        let gateway_task_id = request.task_id.clone();
        #[cfg(feature = "gateway")]
        let cancellation_guard = track_request_cancellation(&context, self.relay_session_id);
        #[cfg(feature = "gateway")]
        if let Some(pool) = self.current_upstream_pool().await {
            return Box::pin(pool.update_task_routed_typed(
                request,
                self.request_subject(&context),
                &caller_view.route_scope.task_authorization(),
                &gateway_task_id,
                context.peer.clone(),
                labby_gateway::upstream::pool::TaskCallContext {
                    capabilities: crate::mcp::context::forwardable_client_capabilities(Some(
                        &context.meta,
                    )),
                    cancellation: cancellation_guard.cancellation().token.clone(),
                },
            ))
            .await
            .map_err(labby_gateway::upstream::pool::task_route_protocol_error);
        }
        Err(ErrorData::invalid_params("task not found", None))
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let caller_view = self.for_caller(&context.extensions).await;
        if is_tool_task(&request.task_id) {
            return self.cancel_tool_task(&request.task_id, &context);
        }
        let gateway_task_id = request.task_id.clone();
        #[cfg(feature = "gateway")]
        let cancellation_guard = track_request_cancellation(&context, self.relay_session_id);
        #[cfg(feature = "gateway")]
        if let Some(pool) = self.current_upstream_pool().await {
            return Box::pin(pool.cancel_task_routed_typed(
                request,
                self.request_subject(&context),
                &caller_view.route_scope.task_authorization(),
                &gateway_task_id,
                context.peer.clone(),
                labby_gateway::upstream::pool::TaskCallContext {
                    capabilities: crate::mcp::context::forwardable_client_capabilities(Some(
                        &context.meta,
                    )),
                    cancellation: cancellation_guard.cancellation().token.clone(),
                },
            ))
            .await
            .map_err(labby_gateway::upstream::pool::task_route_protocol_error);
        }
        Err(ErrorData::invalid_params("task not found", None))
    }
}

/// Extension capability map, for tests that assert what `initialize` declares.
#[cfg(test)]
pub(crate) fn mcp_extensions_for_test() -> ExtensionCapabilities {
    mcp_extensions(true)
}

impl LabMcpServer {
    /// Whether a missing per-request `AuthContext` may be read as trusted local
    /// stdio on *this* server's transport.
    ///
    /// The in-process peer is served over a duplex pipe with no HTTP layer, so
    /// it produces `None` for every caller — including a remote non-admin one
    /// arriving through Code Mode. This is an allow-list: any future transport
    /// fails closed until it explicitly proves that absent auth means local.
    pub(crate) fn absent_auth_trust(&self) -> crate::mcp::context::AbsentAuth {
        if TRANSPORTS_TRUSTING_ABSENT_AUTH.contains(&self.transport_label) {
            crate::mcp::context::AbsentAuth::TrustedLocal
        } else {
            crate::mcp::context::AbsentAuth::Untrusted
        }
    }
    /// Whether this request comes from the local owner over process stdio.
    ///
    /// `labby mcp` is spawned by the OS user who owns `LABBY_HOME`, has no
    /// network listener, and carries neither a request `AuthContext` nor a
    /// verified identity. Such a caller already has the CLI's authority over
    /// that installation's files, so installation-scoped gateway management
    /// is granted to it without an access-store principal. Loopback HTTP is
    /// deliberately excluded: any local process can reach it.
    pub(crate) fn is_stdio_local_owner(&self, context: &RequestContext<RoleServer>) -> bool {
        let stdio =
            self.transport_label == "stdio" || (cfg!(test) && self.transport_label == "test");
        stdio
            && super::context::auth_context_from_extensions(&context.extensions).is_none()
            && super::context::verified_identity_from_extensions(&context.extensions).is_none()
    }

    /// Whether a legacy (`initialize`) session on this transport is a
    /// persistent bidirectional session that notifications and legacy
    /// server-to-client requests can reach. Only stdio is: HTTP is stateless
    /// one-shot, and the in-process transport carries per-request caller
    /// authority that an `initialize`-time registration could not honour.
    pub(crate) fn legacy_sessions_have_persistent_peer(&self) -> bool {
        self.transport_label == "stdio" || (cfg!(test) && self.transport_label == "test")
    }

    /// Register a legacy session's own peer for catalog and resource-update
    /// fanout, exactly as a modern `subscriptions/listen` sink is registered:
    /// the same per-caller `PeerContract` (route scope, audience, OAuth
    /// subject) filters what it is told.
    async fn register_legacy_peer(&self, context: &NotificationContext<RoleServer>) {
        if !self.legacy_sessions_have_persistent_peer() {
            return;
        }
        let Some(peer_info) = context.peer.peer_info() else {
            return;
        };
        if peer_info.protocol_version.as_str() >= ProtocolVersion::V_2026_07_28.as_str() {
            return;
        }
        // The notification carries the same transport extensions as the
        // session's requests, so the contract derived here is the one its
        // `tools/list` sees.
        let mut request_context =
            RequestContext::new(rmcp::model::NumberOrString::Number(0), context.peer.clone());
        request_context.extensions = context.extensions.clone();
        let contract = self.peer_contract_for_request(&request_context);
        let owner = self.request_subject(&request_context).map(str::to_owned);
        let target = crate::mcp::peers::LegacyPeerTarget::new(context.peer.clone());
        let registered = crate::mcp::peers::RegisteredPeer::from_legacy_peer(
            target,
            owner,
            contract,
            self.relay_session_id,
        );
        let registration_id = registered.registration_id;
        let session = self.relay_session_id;
        let pruned_peer_count = crate::mcp::peers::prune_closed_peers(&self.peers).await;
        {
            let mut peers = self.peers.write().await;
            // A re-initialize on the same session replaces its registration.
            peers.retain(|peer| peer.legacy_session != Some(session));
            if peers.len() >= labby_runtime::client_registry::MAX_CLIENTS {
                tracing::warn!(
                    surface = "mcp",
                    service = "peers",
                    action = "peer.connect",
                    phase = "legacy.initialized",
                    peer_count = peers.len(),
                    "notification registry is full; legacy session will not receive change notifications"
                );
                return;
            }
            peers.push(registered);
            tracing::info!(
                surface = "mcp",
                service = "peers",
                action = "peer.connect",
                subsystem = "mcp_server",
                phase = "legacy.initialized",
                peer_count = peers.len(),
                pruned_peer_count,
                route_scope = self.route_scope.label(),
                protocol_version = %peer_info.protocol_version,
                "legacy mcp session registered for change notifications"
            );
        }
        // rmcp has no session-end hook. Drop the registration once the
        // session's transport closes, independent of whether a notification
        // ever fails to send. Hold the registry weakly so the watcher never
        // keeps a shut-down server's registry alive.
        let peers = Arc::downgrade(&self.peers);
        let peer = context.peer.clone();
        tokio::spawn(async move {
            const POLL: std::time::Duration = std::time::Duration::from_secs(2);
            loop {
                tokio::time::sleep(POLL).await;
                let Some(peers) = peers.upgrade() else {
                    return;
                };
                let mut guard = peers.write().await;
                if !guard
                    .iter()
                    .any(|registered| registered.registration_id == registration_id)
                {
                    return;
                }
                if peer.is_transport_closed() {
                    guard.retain(|registered| registered.registration_id != registration_id);
                    tracing::info!(
                        surface = "mcp",
                        service = "peers",
                        action = "peer.disconnect",
                        subsystem = "mcp_server",
                        phase = "legacy.closed",
                        peer_count = guard.len(),
                        "legacy mcp session disconnected"
                    );
                    return;
                }
            }
        });
    }

    /// This handler's own legacy registration, if its session registered one.
    async fn legacy_peer_target(&self) -> Option<crate::mcp::peers::LegacyPeerTarget> {
        if !self.legacy_sessions_have_persistent_peer() {
            return None;
        }
        self.peers
            .read()
            .await
            .iter()
            .find(|peer| peer.legacy_session == Some(self.relay_session_id))
            .and_then(|peer| match &peer.target {
                crate::mcp::peers::NotificationTarget::LegacyPeer(target) => Some(target.clone()),
                crate::mcp::peers::NotificationTarget::Subscription(..) => None,
            })
    }

    /// Record a complete `tools/list` as the contract this session was last
    /// told about: the per-subject baseline a later `subscriptions/listen`
    /// claims, and, for a registered legacy session, its fanout baseline.
    pub(crate) async fn publish_listed_tool_contract(
        &self,
        subject: Option<String>,
        contract: crate::mcp::catalog::ToolCatalogSnapshot,
    ) {
        if self.legacy_sessions_have_persistent_peer()
            && let Some(registered) = self
                .peers
                .write()
                .await
                .iter_mut()
                .find(|peer| peer.legacy_session == Some(self.relay_session_id))
        {
            registered.last_contract = Some(contract.clone());
        }
        self.last_listed_tool_contract
            .write()
            .await
            .publish(subject, contract);
    }

    /// Whether `uri` is an exact resource URI some upstream visible on this
    /// route has acknowledged for update delivery.
    #[cfg(feature = "gateway")]
    fn resource_uri_deliverable(
        &self,
        uri: &str,
        deliverable: &std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    ) -> bool {
        self.route_scope.exposes_resources()
            && deliverable.get(uri).is_some_and(|owners| {
                owners
                    .iter()
                    .any(|owner| self.route_scope.allows_upstream(owner))
            })
    }

    fn resource_uri_subscribable(&self, uri: &str) -> bool {
        #[cfg(feature = "gateway")]
        {
            let deliverable = self
                .gateway_manager
                .as_ref()
                .and_then(|manager| manager.current_pool_sync())
                .map(|pool| pool.subscribable_resource_uris_snapshot())
                .unwrap_or_default();
            self.resource_uri_deliverable(uri, &deliverable)
        }
        #[cfg(not(feature = "gateway"))]
        {
            let _ = uri;
            false
        }
    }

    /// Deadline for one legacy server-to-client request in the MRTR downgrade:
    /// the configured relay timeout, since both wait on a human.
    async fn legacy_input_timeout(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> std::time::Duration {
        #[cfg(feature = "gateway")]
        if super::legacy_input::is_legacy_request(context)
            && let Some(pool) = self.current_upstream_pool().await
        {
            return pool.relay_timeout();
        }
        #[cfg(not(feature = "gateway"))]
        let _ = context;
        super::legacy_input::DEFAULT_LEGACY_INPUT_TIMEOUT
    }

    /// `source` attributes the emission — see `labby_runtime::catalog_notify`.
    /// Per-call sites pass their own label so a notification triggered by a
    /// tool call is never confused with a gateway reconcile.
    pub(crate) async fn notify_possible_tool_change(&self, source: &'static str) {
        if !self
            .peers
            .read()
            .await
            .iter()
            .any(|peer| peer.target.wants_tool_list_changed())
        {
            return;
        }
        // Scheduled, not sent: this runs at the tail of a tool call, and the
        // caller's turn is still open. Delivering here would invalidate the
        // binding that call is using. See `catalog_coalesce`.
        crate::mcp::catalog_coalesce::schedule_catalog_notification(
            &self.peers,
            crate::mcp::catalog_notifications::CatalogNotificationChanges::new(true, false, false),
            source,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[cfg(feature = "gateway")]
    use super::verify_upstream_subject_resolution_support;
    use super::{
        LabMcpServer, MCP_RELAY_CANCELLATION_REQUEST_METHOD, MCP_RELAY_CANCELLATION_TOKEN_META_KEY,
        ServerCapabilities, ServerConfig, cancel_tracked_request_by_token,
        request_cancellation_key, restore_request_meta, track_request_cancellation,
        withhold_legacy_unusable_capabilities,
    };
    use crate::mcp::catalog_notifications::{CatalogNotificationChanges, notify_catalog_peers};
    use crate::registry::ToolRegistry;
    use rmcp::ServerHandler;
    use rmcp::ServiceExt;
    use rmcp::model::{
        CustomRequest, CustomResult, NumberOrString, ProtocolVersion, ServerNotification,
        SubscriptionFilter,
    };
    use rmcp::service::{ClientLifecycleMode, ClientServiceExt};

    fn stateless_test_server(peers: crate::mcp::peers::PeerRegistry) -> LabMcpServer {
        LabMcpServer {
            registry: std::sync::Arc::new(ToolRegistry::new()),
            access_runtime: std::sync::Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
            installation_id: None,
            file_stash_runtime: std::sync::Arc::new(crate::file_stash::FileStashRuntime::blocked()),
            #[cfg(feature = "gateway")]
            gateway_manager: None,
            peers,
            code_mode_app_state: Default::default(),
            last_listed_tool_contract: Default::default(),
            route_runtime: Default::default(),
            #[cfg(feature = "gateway")]
            client_registry: Default::default(),
            transport_label: "test",
            route_scope: crate::mcp::route_scope::McpRouteScope::Root,
            relay_session_id: 0,
            code_mode_widget_callbacks_enabled_for_test: false,
        }
    }

    #[cfg(feature = "skills")]
    #[tokio::test]
    async fn native_skills_handlers_list_get_and_directory() {
        use rmcp::model::{GetSkillRequestParams, ReadResourceDirectoryRequestParams};
        use rmcp::service::RequestContext;
        let server = stateless_test_server(Default::default());
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let context = || RequestContext::new(NumberOrString::Number(1), running.peer().clone());
        let listed = running
            .service()
            .list_skills(None, context())
            .await
            .expect("native list hook");
        let skill = listed
            .skills
            .iter()
            .find(|skill| skill.uri == "skill://labby/using-labby/SKILL.md")
            .expect("first-party skill");
        let fetched = running
            .service()
            .get_skill(GetSkillRequestParams::new(&skill.uri), context())
            .await
            .expect("native get hook");
        assert_eq!(
            serde_json::to_value(&fetched.skill).unwrap(),
            serde_json::to_value(skill).unwrap()
        );
        let directory = running
            .service()
            .read_resource_directory(
                ReadResourceDirectoryRequestParams::new("skill://labby/using-labby"),
                context(),
            )
            .await
            .expect("native directory hook");
        assert!(
            directory
                .resources
                .iter()
                .any(|resource| resource.uri == skill.uri)
        );
        running.cancel().await.unwrap();
    }

    #[cfg(all(feature = "skills", feature = "gateway", feature = "proxy-testkit"))]
    #[tokio::test]
    async fn directories_stay_open_when_a_connected_servers_skills_are_passed_on() {
        use labby_gateway::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
        use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
        use labby_runtime::skills::wire::{
            RESOURCES_DIRECTORY_READ_METHOD, SKILLS_EXTENSION_KEY, SKILLS_LIST_METHOD,
        };
        use rmcp::model::CacheScope;
        use rmcp::service::RequestContext;
        use std::sync::Arc;

        let directory = tempfile::tempdir().unwrap();
        let manager = Arc::new(GatewayManager::new(
            directory.path().join("gateway.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let mut server = stateless_test_server(Default::default());
        server.gateway_manager = Some(Arc::clone(&manager));
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let context = || RequestContext::new(NumberOrString::Number(1), running.peer().clone());
        let initial = running.service().discover(context()).await.unwrap();
        assert_eq!(
            initial.capabilities.extensions.as_ref().unwrap()[SKILLS_EXTENSION_KEY]
                .get("directoryRead"),
            Some(&serde_json::Value::Bool(true))
        );
        assert_eq!(initial.ttl_ms, 0);
        assert_eq!(initial.cache_scope, CacheScope::Private);
        assert!(initial.capabilities.supports_tasks());
        let directory_request = CustomRequest::new(
            RESOURCES_DIRECTORY_READ_METHOD,
            Some(serde_json::json!({"uri":"skill://labby/using-labby"})),
        );
        let result = rmcp::Service::handle_request(
            running.service(),
            rmcp::model::ClientRequest::ReadResourceDirectoryRequest(
                rmcp::model::ReadResourceDirectoryRequest::new(
                    rmcp::model::ReadResourceDirectoryRequestParams::new(
                        "skill://labby/using-labby",
                    ),
                ),
            ),
            context(),
        )
        .await
        .expect("advertised native directory dispatch");
        let result = CustomResult::new(serde_json::to_value(result).unwrap());
        assert_ne!(
            result.0["resources"].as_array().unwrap(),
            &Vec::<serde_json::Value>::new()
        );
        let listed = running
            .service()
            .list_resources(None, context())
            .await
            .unwrap();
        let manifest = listed
            .resources
            .iter()
            .find(|resource| resource.uri == "skill://labby/using-labby/SKILL.md")
            .unwrap();
        let directory_manifest = result.0["resources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|resource| resource["uri"] == manifest.uri)
            .unwrap();
        assert_eq!(
            *directory_manifest,
            serde_json::to_value(manifest).unwrap(),
            "directory and resource listings must expose identical canonical manifest metadata"
        );
        let remote: UpstreamConfig = serde_json::from_value(serde_json::json!({
            "name":"remote", "url":"http://127.0.0.1:1/mcp", "enabled":true, "proxy_skills":true
        }))
        .unwrap();
        manager
            .seed_config_unchecked_for_tests(GatewayConfig {
                upstream: vec![remote],
                ..Default::default()
            })
            .await;
        // The server above is down. Labby's own folders stay open all the same.
        let own = running
            .service()
            .on_custom_request(directory_request, context())
            .await
            .unwrap();
        assert_eq!(own.0["resources"], result.0["resources"]);
        let changed = running.service().discover(context()).await.unwrap();
        assert_eq!(
            changed.capabilities.extensions.as_ref().unwrap()[SKILLS_EXTENSION_KEY]
                .get("directoryRead"),
            Some(&serde_json::Value::Bool(true))
        );
        running
            .service()
            .on_custom_request(
                CustomRequest::new(
                    RESOURCES_DIRECTORY_READ_METHOD,
                    Some(serde_json::json!({"uri":"skill://remote/skill/any"})),
                ),
                context(),
            )
            .await
            .expect_err("a folder of a server that is down has no answer");
        let skills = running
            .service()
            .on_custom_request(
                CustomRequest::new(SKILLS_LIST_METHOD, Some(serde_json::json!({}))),
                context(),
            )
            .await
            .unwrap();
        assert!(
            skills.0["skills"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["uri"] == "skill://labby/using-labby/SKILL.md")
        );
        running.cancel().await.unwrap();
    }

    #[tokio::test]
    async fn usage_attribution_uses_current_client_metadata_without_changing_authority() {
        let server = stateless_test_server(Default::default());
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        running.peer().set_peer_info(rmcp::model::ClientConfig::new(
            rmcp::model::ClientCapabilities::default(),
            rmcp::model::Implementation::new("legacy-client", "1"),
        ));
        let mut context =
            rmcp::service::RequestContext::new(NumberOrString::Number(1), running.peer().clone());
        let legacy = running.service().request_usage_attribution(&context);
        assert_eq!(legacy.client_name.as_deref(), Some("legacy-client"));
        for name in ["request-one", "request-two"] {
            context.meta = rmcp::model::RequestMetaObject::with_client_context(
                ProtocolVersion::V_2026_07_28,
                rmcp::model::Implementation::new(name, "2\n3"),
                rmcp::model::ClientCapabilities::default(),
            );
            let attribution = running.service().request_usage_attribution(&context);
            assert_eq!(attribution.client_name.as_deref(), Some(name));
            assert_eq!(attribution.client_version.as_deref(), Some("23"));
            assert_eq!(attribution.inbound_actor, None);
            assert_eq!(running.service().request_subject(&context), None);
        }
        running.cancel().await.unwrap();
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn legacy_initialize_and_later_metadata_update_one_observed_client() {
        let server = stateless_test_server(Default::default());
        let registry = server.client_registry.clone();
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let context =
            rmcp::service::RequestContext::new(NumberOrString::Number(1), running.peer().clone());
        running
            .service()
            .initialize(
                rmcp::model::InitializeRequestParams::new(
                    rmcp::model::ClientCapabilities::default(),
                    rmcp::model::Implementation::new("legacy-client", "1.0"),
                ),
                context,
            )
            .await
            .expect("legacy initialize");
        let first = registry.list().await;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].client_name.as_deref(), Some("legacy-client"));

        let mut context =
            rmcp::service::RequestContext::new(NumberOrString::Number(2), running.peer().clone());
        context.meta = rmcp::model::RequestMetaObject::with_client_context(
            ProtocolVersion::V_2026_07_28,
            rmcp::model::Implementation::new("request-client", "2.0"),
            rmcp::model::ClientCapabilities::default(),
        );
        drop(running.service().list_tools(None, context).await);
        let observed = registry.list().await;
        assert_eq!(observed.len(), 2);
        assert_eq!(observed[1].client_name.as_deref(), Some("request-client"));
        assert_eq!(observed[1].observation_count, 1);
        assert!(observed[1].last_seen_at.is_some());
    }

    #[test]
    fn initialize_support_declares_every_adapted_protocol() {
        let server = stateless_test_server(Default::default());

        assert_eq!(
            server.supported_protocol_versions().as_ref(),
            ProtocolVersion::KNOWN_VERSIONS
        );
    }

    #[test]
    fn typed_request_meta_survives_empty_context_at_handler_boundary() {
        let mut typed = Some(rmcp::model::RequestMetaObject::new());
        typed
            .as_mut()
            .expect("typed metadata")
            .0
            .0
            .insert("typed.trace".to_string(), serde_json::json!("preserve-me"));
        let empty_context = rmcp::model::RequestMetaObject::new();

        let private_keys = [
            labby_runtime::caller_auth::CALLER_AUTH_META_KEY,
            labby_runtime::caller_auth::CALLER_UPSTREAM_SCOPE_META_KEY,
        ];
        for key in private_keys {
            typed
                .as_mut()
                .unwrap()
                .insert(key.into(), serde_json::Value::Null);
        }
        #[cfg(feature = "gateway")]
        {
            let mut internal = typed.clone();
            restore_request_meta(
                &mut internal,
                &empty_context,
                crate::mcp::in_process_peer::IN_PROCESS_TRANSPORT_LABEL,
            );
            assert_eq!(internal, typed);
        }
        for transport in ["http", "stdio"] {
            let mut external = typed.clone();
            restore_request_meta(&mut external, &empty_context, transport);
            assert!(
                private_keys
                    .iter()
                    .all(|key| !external.as_ref().unwrap().contains_key(*key))
            );
        }
        restore_request_meta(&mut typed, &empty_context, "http");

        assert_eq!(
            typed.as_ref().and_then(|meta| meta.0.0.get("typed.trace")),
            Some(&serde_json::json!("preserve-me"))
        );

        let mut context = rmcp::model::RequestMetaObject::new();
        context.0.0.insert(
            "context.trace".to_string(),
            serde_json::json!("replace-typed"),
        );
        restore_request_meta(&mut typed, &context, "http");
        assert_eq!(typed.as_ref(), Some(&context));
    }

    #[tokio::test]
    async fn relay_cancellation_custom_request_cancels_tracked_token() {
        let server = stateless_test_server(Default::default());
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let mut tracked_context = rmcp::service::RequestContext::new(
            NumberOrString::String(std::sync::Arc::from("tracked-request")),
            running.peer().clone(),
        );
        tracked_context.meta.0.0.insert(
            MCP_RELAY_CANCELLATION_TOKEN_META_KEY.to_string(),
            serde_json::Value::String("handler-correlation-test".to_string()),
        );
        let tracked = track_request_cancellation(&tracked_context, 0);
        let cancellation = tracked.cancellation();

        let result = running
            .service()
            .on_custom_request(
                CustomRequest::new(
                    MCP_RELAY_CANCELLATION_REQUEST_METHOD,
                    Some(serde_json::json!({
                        "reason": "downstream request cancelled",
                        "token": "handler-correlation-test",
                    })),
                ),
                rmcp::service::RequestContext::new(
                    NumberOrString::String(std::sync::Arc::from("cancellation-request")),
                    running.peer().clone(),
                ),
            )
            .await
            .expect("relay cancellation request succeeds");
        let CustomResult(value) = result;

        assert_eq!(value["cancelled"], true);
        assert!(
            cancellation.token.is_cancelled(),
            "custom request must cancel the correlated request token"
        );
    }

    #[tokio::test]
    async fn tracked_cancellation_inherits_native_request_cancellation() {
        let server = stateless_test_server(Default::default());
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let context = rmcp::service::RequestContext::new(
            NumberOrString::String(std::sync::Arc::from("native-cancelled-request")),
            running.peer().clone(),
        );
        let native_cancellation = context.ct.clone();
        let tracked = track_request_cancellation(&context, 0);
        let cancellation = tracked.cancellation();

        native_cancellation.cancel();

        assert!(
            cancellation.token.is_cancelled(),
            "rmcp request cancellation and transport teardown must propagate to the tracked token"
        );
    }

    #[tokio::test]
    async fn numeric_and_string_request_ids_have_distinct_cancellation_keys() {
        let server = stateless_test_server(Default::default());
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let numeric =
            rmcp::service::RequestContext::new(NumberOrString::Number(1), running.peer().clone());
        let string = rmcp::service::RequestContext::new(
            NumberOrString::String(std::sync::Arc::from("1")),
            running.peer().clone(),
        );

        assert_ne!(
            request_cancellation_key(&numeric, 7),
            request_cancellation_key(&string, 7),
            "JSON-RPC numeric 1 and string \"1\" must not share a cancellation key"
        );
    }

    #[tokio::test]
    async fn relay_cancellation_custom_request_reports_untracked_token() {
        let server = stateless_test_server(Default::default());
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );

        let result = running
            .service()
            .on_custom_request(
                CustomRequest::new(
                    MCP_RELAY_CANCELLATION_REQUEST_METHOD,
                    Some(serde_json::json!({
                        "reason": "downstream request cancelled",
                        "token": "untracked-handler-correlation-test",
                    })),
                ),
                rmcp::service::RequestContext::new(
                    NumberOrString::String(std::sync::Arc::from("untracked-cancellation-request")),
                    running.peer().clone(),
                ),
            )
            .await
            .expect("untracked relay cancellation request still receives an acknowledgement");
        let CustomResult(value) = result;

        assert_eq!(
            value["cancelled"], false,
            "side channel must not claim cancellation for an untracked handler path"
        );
    }

    #[tokio::test]
    async fn stale_cancellation_guard_cannot_remove_other_same_key_request() {
        let server = stateless_test_server(Default::default());
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let mut context = rmcp::service::RequestContext::new(
            NumberOrString::String(std::sync::Arc::from("duplicate-request")),
            running.peer().clone(),
        );
        context.meta.0.0.insert(
            MCP_RELAY_CANCELLATION_TOKEN_META_KEY.to_string(),
            serde_json::Value::String("duplicate-correlation-token".to_string()),
        );

        let stale_guard = track_request_cancellation(&context, 0);
        let stale_cancellation = stale_guard.cancellation();
        let current_guard = track_request_cancellation(&context, 0);
        let current_cancellation = current_guard.cancellation();
        drop(stale_guard);

        assert!(
            cancel_tracked_request_by_token("duplicate-correlation-token"),
            "dropping the stale guard must leave the newer request registered"
        );
        assert!(current_cancellation.token.is_cancelled());
        assert!(
            !stale_cancellation.token.is_cancelled(),
            "a completed request must be removed from the shared cancellation key"
        );
    }

    #[tokio::test]
    async fn same_key_live_requests_are_all_cancelled() {
        let server = stateless_test_server(Default::default());
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let mut context = rmcp::service::RequestContext::new(
            NumberOrString::String(std::sync::Arc::from("shared-request-id")),
            running.peer().clone(),
        );
        context.meta.0.0.insert(
            MCP_RELAY_CANCELLATION_TOKEN_META_KEY.to_string(),
            serde_json::Value::String("shared-live-correlation-token".to_string()),
        );

        let first_guard = track_request_cancellation(&context, 0);
        let first = first_guard.cancellation();
        let second_guard = track_request_cancellation(&context, 0);
        let second = second_guard.cancellation();

        assert!(cancel_tracked_request_by_token(
            "shared-live-correlation-token"
        ));
        assert!(
            first.token.is_cancelled() && second.token.is_cancelled(),
            "an ambiguous stateless fallback key must not silently orphan either live request"
        );
    }

    fn fully_advertised_info() -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .enable_prompts()
                .enable_prompts_list_changed()
                .enable_resources()
                .enable_resources_list_changed()
                .enable_resources_subscribe()
                .build(),
        )
    }

    /// A legacy session on stateless HTTP is a one-shot peer per POST: nothing
    /// can be pushed to it, so it must not be told `listChanged` or
    /// `resources.subscribe` is available. Regression guard for the
    /// capability-honesty defect in issue #211, widened to the list flags.
    #[test]
    fn stateless_legacy_initialize_withholds_every_push_capability() {
        let mut info = fully_advertised_info();
        assert_eq!(
            info.capabilities
                .resources
                .as_ref()
                .and_then(|c| c.subscribe),
            Some(true),
            "fixture must start with the capability advertised, or this test proves nothing"
        );

        withhold_legacy_unusable_capabilities(&mut info, false);

        let resources = info.capabilities.resources.as_ref().expect("resources");
        assert_eq!(resources.subscribe, None);
        assert_eq!(resources.list_changed, None);
        assert_eq!(
            info.capabilities
                .tools
                .as_ref()
                .and_then(|c| c.list_changed),
            None
        );
        assert_eq!(
            info.capabilities
                .prompts
                .as_ref()
                .and_then(|c| c.list_changed),
            None
        );
        assert!(
            info.capabilities.tools.is_some() && info.capabilities.prompts.is_some(),
            "withholding push flags must not drop the primitives themselves"
        );
    }

    /// rmcp refuses `subscriptions/listen` from a legacy session, the only way
    /// `notifications/events/list_changed` reaches a client, so a stateless
    /// legacy session must not be told Events `listChanged` either.
    #[cfg(feature = "gateway")]
    #[test]
    fn stateless_legacy_initialize_withholds_events_list_changed() {
        let events = || {
            let mut info = fully_advertised_info();
            info.capabilities
                .extensions
                .get_or_insert_with(Default::default)
                .insert(
                    crate::mcp::agent_events::EVENTS_EXTENSION.to_owned(),
                    serde_json::Map::from_iter([(
                        "listChanged".to_owned(),
                        serde_json::Value::Bool(true),
                    )]),
                );
            info
        };
        let list_changed = |info: &ServerConfig| {
            info.capabilities
                .extensions
                .as_ref()
                .and_then(|extensions| extensions.get(crate::mcp::agent_events::EVENTS_EXTENSION))
                .expect("Events stays advertised")
                .get("listChanged")
                .cloned()
        };

        let mut stateless = events();
        withhold_legacy_unusable_capabilities(&mut stateless, false);
        assert_eq!(list_changed(&stateless), None);

        let mut persistent = events();
        withhold_legacy_unusable_capabilities(&mut persistent, true);
        assert_eq!(
            list_changed(&persistent),
            Some(serde_json::Value::Bool(true))
        );
    }

    /// A persistent legacy session (stdio) is registered for fanout and has a
    /// `resources/subscribe` handler, so it keeps every flag.
    #[test]
    fn persistent_legacy_initialize_keeps_push_capabilities() {
        let mut info = fully_advertised_info();
        withhold_legacy_unusable_capabilities(&mut info, true);
        let resources = info.capabilities.resources.as_ref().expect("resources");
        assert_eq!(resources.subscribe, Some(true));
        assert_eq!(resources.list_changed, Some(true));
        assert_eq!(
            info.capabilities
                .tools
                .as_ref()
                .and_then(|c| c.list_changed),
            Some(true)
        );
        assert_eq!(
            info.capabilities
                .prompts
                .as_ref()
                .and_then(|c| c.list_changed),
            Some(true)
        );
    }

    /// The withholding must not depend on `resources` being present — under
    /// `--no-default-features` the gateway-conditional branch never runs.
    #[test]
    fn withholding_is_safe_when_no_resource_capability_is_advertised() {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        withhold_legacy_unusable_capabilities(&mut info, false);
        assert!(info.capabilities.resources.is_none());
        assert!(
            info.capabilities.tools.is_some(),
            "unrelated capabilities must survive"
        );
    }

    /// `get_info` — the path `discover` returns to modern clients — must keep
    /// the flag. rmcp intersects a requested `SubscriptionFilter` against it
    /// (`SubscriptionFilter::supported_by`), so clearing it globally instead of
    /// per-session would silence modern subscriptions and the gateway's own
    /// upstream negotiation.
    #[test]
    fn get_info_does_not_withhold_capabilities_from_modern_sessions() {
        let server = stateless_test_server(Default::default());
        let info = server.get_info();

        // This fixture has no gateway manager, so `subscribe` is not advertised
        // in the first place. What this locks in is that `get_info` performs no
        // withholding of its own: the resource capability it does advertise is
        // unmodified, and withholding happens only on the legacy path.
        assert_eq!(
            info.capabilities
                .resources
                .as_ref()
                .and_then(|c| c.list_changed),
            Some(true),
            "get_info must return capabilities untouched by legacy withholding"
        );
    }

    #[cfg(feature = "skills")]
    #[test]
    fn server_instructions_advertise_skills_and_code_mode_paths() {
        let server = stateless_test_server(Default::default());
        let instructions = server.get_info().instructions.unwrap();
        assert!(instructions.contains("skills/list"));
        assert!(instructions.contains("resources/read"));
        assert!(instructions.contains("codemode.listSkills()"));
        assert!(instructions.contains("skill://labby/using-labby/SKILL.md"));
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn server_instructions_include_runtime_limits_and_artifact_helpers() {
        let temp = tempfile::tempdir().expect("tempdir");
        let manager = crate::dispatch::gateway::config_store::test_gateway_manager(
            temp.path().join("config.toml"),
            Default::default(),
        );
        let mut config = crate::config::LabConfig::default();
        config.code_mode.timeout_ms = 180_000;
        config.code_mode.max_response_bytes = 65536;
        manager
            .seed_config_unchecked_for_tests(config.to_gateway_config())
            .await;
        let mut server = stateless_test_server(Default::default());
        server.gateway_manager = Some(std::sync::Arc::new(manager));
        let instructions = server.get_info().instructions.expect("instructions");
        assert!(instructions.contains("180000 milliseconds"));
        assert!(instructions.contains("65536 response bytes"));
        assert!(instructions.contains("codemode.readArtifact(id)"));
        assert!(instructions.contains("codemode.listResources('labby')"));
    }

    #[test]
    fn server_capabilities_advertise_list_changed_support() {
        let server = stateless_test_server(Default::default());

        let info = server.get_info();
        assert_eq!(info.server_info.name, "labby");
        assert_eq!(info.server_info.version, env!("CARGO_PKG_VERSION"));
        // SEP-2127: the live identity agrees with Labby's Server Card.
        assert_eq!(
            info.server_info.title.as_deref(),
            Some(crate::mcp::native_metadata::LABBY_TITLE)
        );
        assert_eq!(
            info.server_info.description.as_deref(),
            Some(crate::mcp::native_metadata::LABBY_DESCRIPTION)
        );
        assert_eq!(
            info.capabilities.tools.and_then(|c| c.list_changed),
            Some(true)
        );
        assert_eq!(
            info.capabilities.resources.and_then(|c| c.list_changed),
            Some(true)
        );
        assert_eq!(
            info.capabilities.prompts.and_then(|c| c.list_changed),
            Some(true)
        );
        assert!(
            info.capabilities.logging.is_none(),
            "2026-07-28 removes logging/setLevel and must not advertise legacy logging"
        );
        assert!(
            info.capabilities.completions.is_some(),
            "RMCP completion capability must be advertised"
        );
        if let Some(extensions) = info.capabilities.extensions.as_ref() {
            for invented_auth_extension in [
                "io.modelcontextprotocol/enterprise-managed-authorization",
                "io.modelcontextprotocol/oauth-client-credentials",
                "io.modelcontextprotocol/client-id-metadata-document",
            ] {
                assert!(
                    !extensions.contains_key(invented_auth_extension),
                    "OAuth extensions are discovered through authorization metadata, not MCP initialize capabilities"
                );
            }
        }

        #[cfg(feature = "gateway")]
        {
            // MCP Apps UI extension (SEP-1865) must be advertised so hosts render
            // the Code Mode inspector widgets.
            let extensions = info
                .capabilities
                .extensions
                .expect("MCP Apps UI extension capability must be advertised");
            let ui_ext = extensions
                .get("io.modelcontextprotocol/ui")
                .expect("io.modelcontextprotocol/ui extension must be present");
            assert_eq!(
                ui_ext.get("mimeTypes"),
                Some(&serde_json::json!(["text/html;profile=mcp-app"])),
                "UI extension must advertise the mcp-app widget MIME type"
            );
            assert!(
                !extensions.contains_key("io.modelcontextprotocol/files"),
                "files is advertised per route from upstreams, never unconditionally"
            );
        }
        #[cfg(not(feature = "gateway"))]
        assert!(
            info.capabilities.extensions.is_none(),
            "no-gateway builds must not advertise MCP Apps UI"
        );
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn channel_logs_typed_renewal_and_delivery_store_failures() {
        use crate::dispatch::codemode_notices::NoticeStore;
        use crate::mcp::claude_channel::ChannelSession;
        use crate::test_support::{SharedBuf, captured_logs};
        use tracing::instrument::WithSubscriber as _;

        let dir = crate::dispatch::codemode_notices::test_root();
        let store = NoticeStore::open_at(dir.path()).unwrap();
        // Registering an inbox still works; only the subsequent notice SELECT fails.
        rusqlite::Connection::open(dir.path().join("agent-notifications/inbox.sqlite3"))
            .unwrap()
            .execute_batch("ALTER TABLE agent_notices RENAME COLUMN source TO missing_source")
            .unwrap();
        let (transport, _client) = tokio::io::duplex(1024);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            stateless_test_server(Default::default()),
            transport,
            None,
        );
        for (store, expected) in [
            (NoticeStore::disabled(), "channel inbox renewal failed"),
            (store, "channel notice delivery read failed"),
        ] {
            let channel = ChannelSession::new(store);
            channel.initialized();
            let logs = SharedBuf::default();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(logs.clone())
                .finish();
            let worker = channel
                .run(running.peer().clone(), None)
                .with_subscriber(subscriber);
            let observed = async {
                loop {
                    if captured_logs(&logs).lines().any(|line| {
                        line.contains(expected)
                            && line.contains("kind=")
                            && line.contains("unavailable")
                    }) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::select! {
                never = worker => match never {},
                result = tokio::time::timeout(Duration::from_secs(3), observed) => assert!(result.is_ok(), "expected {expected} in {}", captured_logs(&logs)),
            }
        }
    }

    #[cfg(feature = "skills")]
    #[tokio::test]
    async fn skills_dispatch_logs_machine_kind_and_numeric_rpc_code() {
        use crate::test_support::{SharedBuf, captured_logs};
        use tracing::instrument::WithSubscriber as _;

        let (transport, _client) = tokio::io::duplex(1024);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            stateless_test_server(Default::default()),
            transport,
            None,
        );
        let context =
            rmcp::service::RequestContext::new(NumberOrString::Number(1), running.peer().clone());
        let request = CustomRequest::new(
            labby_runtime::skills::wire::SKILLS_LIST_METHOD,
            Some(serde_json::json!({"cursor":true})),
        );
        let logs = SharedBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(logs.clone())
            .finish();
        let err = running
            .service()
            .handle_skills_request(&request, &context)
            .with_subscriber(subscriber)
            .await
            .unwrap_err();
        assert_eq!(err.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        let output = captured_logs(&logs);
        assert!(
            output.lines().any(|line| line.contains("dispatch error")
                && line.contains("invalid_param")
                && line.contains("rpc_code=-32602")),
            "{output}"
        );
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn notice_recipient_selection_uses_transport_and_verified_identity() {
        use crate::dispatch::codemode_notices::NoticeConsumer;
        use labby_auth::{Authenticator, VerifiedIdentity};
        let (transport, _peer) = tokio::io::duplex(64);
        let server = stateless_test_server(Default::default());
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        for (transport, auth, identity, expected) in [
            ("stdio", false, None, "stdio"),
            ("http", false, None, "denied"),
            ("http", true, None, "denied"),
            ("http", true, Some(Authenticator::OauthBearer), "oauth"),
            ("http", false, Some(Authenticator::StaticBearer), "denied"),
            (
                "http",
                true,
                Some(Authenticator::StaticBearer),
                "credential",
            ),
            (
                "http",
                true,
                Some(Authenticator::ProductCredential),
                "denied",
            ),
        ] {
            let mut server = stateless_test_server(Default::default());
            server.transport_label = transport;
            let mut context = rmcp::service::RequestContext::new(
                NumberOrString::Number(1),
                running.peer().clone(),
            );
            let (mut parts, _) = axum::http::Request::new(()).into_parts();
            if auth {
                parts
                    .extensions
                    .insert(labby_auth::auth_context::AuthContext {
                        sub: "fixture".into(),
                        actor_key: Some("fixture-actor".into()),
                        scopes: Vec::new(),
                        issuer: "fixture".into(),
                        via_session: false,
                        csrf_token: None,
                        email: None,
                    });
            }
            if identity == Some(Authenticator::OauthBearer) {
                let claims = labby_auth::jwt::AccessClaims {
                    iss: "https://labby.example".into(),
                    sub: "fixture".into(),
                    azp: "fixture-client".into(),
                    identity_issuer: Some("https://accounts.google.com".into()),
                    ..Default::default()
                };
                parts
                    .extensions
                    .insert(labby_auth::auth_context::AuthorizedClientId(
                        "fixture-client".into(),
                    ));
                parts.extensions.insert(
                    labby_auth::verified_identity_from_access_claims(&claims, &Default::default())
                        .unwrap(),
                );
            } else if let Some(kind) = identity {
                parts
                    .extensions
                    .insert(VerifiedIdentity::local_credential(kind, "fixture").unwrap());
            }
            context.extensions.insert(parts);
            let recipient = super::super::notice_identity::notice_recipient(&server, &context);
            let actual = match recipient.map(|recipient| recipient.consumer) {
                None => "denied",
                Some(NoticeConsumer::Stdio { .. }) => "stdio",
                Some(NoticeConsumer::Client { .. }) => "oauth",
                Some(NoticeConsumer::Credential { .. }) => "credential",
                other => panic!("unexpected consumer: {other:?}"),
            };
            assert_eq!(actual, expected);
        }
        running.cancel().await.unwrap();
    }

    #[tokio::test]
    async fn resource_templates_include_required_rc_cache_metadata() {
        let server = stateless_test_server(Default::default());
        let (transport, _client_transport) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let context =
            rmcp::service::RequestContext::new(NumberOrString::Number(1), running.peer().clone());

        let result = running
            .service()
            .list_resource_templates(None, context)
            .await
            .expect("resource templates");

        assert_eq!(result.ttl_ms, Some(0));
        assert_eq!(result.cache_scope, Some(rmcp::model::CacheScope::Private));
        let wire = serde_json::to_value(result).expect("serialize resource templates");
        assert_eq!(wire["resultType"], "complete");
        assert_eq!(wire["ttlMs"], 0);
        assert_eq!(wire["cacheScope"], "private");
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn upstream_subject_resolution_self_test_passes_for_plan_a() {
        verify_upstream_subject_resolution_support().expect("self-test");
    }

    #[cfg(feature = "gateway")]
    mod connected_client_from_discovery_tests {
        use axum::http;
        use rmcp::model::Implementation;

        use super::super::connected_client_from_discovery;

        // Same `Extensions` fabrication as `verify_upstream_subject_resolution_support`
        // above — an `http::request::Parts` carrying an `AuthContext`, wrapped in
        // `rmcp::model::Extensions`.
        fn extensions_with_subject(subject: &str) -> rmcp::model::Extensions {
            extensions_with_subject_and_client(subject, None)
        }

        fn extensions_with_subject_and_client(
            subject: &str,
            authorized_client_id: Option<&str>,
        ) -> rmcp::model::Extensions {
            let actor_key = crate::observability::activity::ActorKeyDeriver::from_secret(
                "connected-client-test-secret",
            )
            .unwrap()
            .derive_subject(subject)
            .unwrap()
            .into_arc();
            let (mut parts, _) = http::Request::new(()).into_parts();
            parts
                .extensions
                .insert(labby_auth::auth_context::AuthContext {
                    sub: subject.to_string(),
                    actor_key: Some(actor_key),
                    scopes: Vec::new(),
                    issuer: "https://lab.example.com".to_string(),
                    via_session: false,
                    csrf_token: None,
                    email: None,
                });
            if let Some(client_id) = authorized_client_id {
                parts
                    .extensions
                    .insert(labby_auth::auth_context::AuthorizedClientId(
                        std::sync::Arc::from(client_id),
                    ));
            }
            let mut extensions = rmcp::model::Extensions::new();
            extensions.insert(parts);
            extensions
        }

        #[test]
        fn never_stores_the_raw_authenticated_subject() {
            let extensions = extensions_with_subject("jacob@example.com");
            let client = connected_client_from_discovery(
                Some(Implementation::new("claude-code", "2.4.1")),
                &extensions,
                "stdio",
                false,
                "2026-01-01T00:00:00Z".to_string(),
            );

            let tag = client.subject_tag.expect("subject_tag must be set");
            assert_ne!(tag, "jacob@example.com", "raw subject must never be stored");
            assert!(
                tag.starts_with("sub:"),
                "expected a redacted `sub:` tag, got {tag:?}"
            );
        }

        #[test]
        fn redaction_is_deterministic_for_the_same_subject() {
            let a = connected_client_from_discovery(
                None,
                &extensions_with_subject("same-subject"),
                "http",
                false,
                "2026-01-01T00:00:00Z".to_string(),
            );
            let b = connected_client_from_discovery(
                None,
                &extensions_with_subject("same-subject"),
                "http",
                false,
                "2026-01-01T00:00:00Z".to_string(),
            );

            assert_eq!(a.subject_tag, b.subject_tag);
        }

        #[test]
        fn distinct_subjects_redact_to_distinct_tags() {
            let a = connected_client_from_discovery(
                None,
                &extensions_with_subject("alice"),
                "http",
                false,
                "2026-01-01T00:00:00Z".to_string(),
            );
            let b = connected_client_from_discovery(
                None,
                &extensions_with_subject("bob"),
                "http",
                false,
                "2026-01-01T00:00:00Z".to_string(),
            );

            assert_ne!(a.subject_tag, b.subject_tag);
        }

        #[test]
        fn authenticated_subject_without_actor_key_yields_no_subject_tag() {
            let (mut parts, _) = http::Request::new(()).into_parts();
            parts
                .extensions
                .insert(labby_auth::auth_context::AuthContext {
                    sub: "raw-subject-must-not-be-derived".to_string(),
                    actor_key: None,
                    scopes: Vec::new(),
                    issuer: "https://lab.example.com".to_string(),
                    via_session: false,
                    csrf_token: None,
                    email: None,
                });
            let mut extensions = rmcp::model::Extensions::new();
            extensions.insert(parts);
            let client = connected_client_from_discovery(
                None,
                &extensions,
                "http",
                false,
                "2026-01-01T00:00:00Z".to_string(),
            );
            assert_eq!(client.subject_tag, None);
        }

        #[test]
        fn no_auth_context_yields_no_subject_tag() {
            let extensions = rmcp::model::Extensions::new();
            let client = connected_client_from_discovery(
                None,
                &extensions,
                "in-process",
                false,
                "2026-01-01T00:00:00Z".to_string(),
            );

            assert_eq!(client.subject_tag, None);
        }

        #[test]
        fn client_info_and_transport_pass_through_unmodified() {
            let extensions = rmcp::model::Extensions::new();
            let client = connected_client_from_discovery(
                Some(Implementation::new("codex-cli", "0.9.2")),
                &extensions,
                "stdio",
                false,
                "2026-01-01T00:00:00Z".to_string(),
            );

            assert_eq!(client.authorized_client_id, None);
            assert_eq!(client.client_name.as_deref(), Some("codex-cli"));
            assert_eq!(client.client_version.as_deref(), Some("0.9.2"));
            assert_eq!(client.transport, "stdio");
            assert_eq!(client.connected_at, "2026-01-01T00:00:00Z");
        }

        #[test]
        fn records_network_origin_and_user_agent_from_the_http_request() {
            let (mut parts, _) = http::Request::new(()).into_parts();
            let peer: std::net::SocketAddr = "100.64.0.7:51000".parse().unwrap();
            parts.extensions.insert(axum::extract::ConnectInfo(peer));
            parts
                .headers
                .insert(http::header::USER_AGENT, "claude-code/2.1".parse().unwrap());
            let mut extensions = rmcp::model::Extensions::new();
            extensions.insert(parts);
            let client = connected_client_from_discovery(
                None,
                &extensions,
                "http",
                false,
                "2026-01-01T00:00:00Z".to_string(),
            );
            assert_eq!(client.network_origin.as_deref(), Some("100.64.0.7"));
            assert_eq!(client.user_agent.as_deref(), Some("claude-code/2.1"));

            let stdio = connected_client_from_discovery(
                None,
                &rmcp::model::Extensions::new(),
                "stdio",
                false,
                "2026-01-01T00:00:00Z".to_string(),
            );
            assert_eq!(stdio.network_origin.as_deref(), Some("local"));
        }

        #[test]
        fn verified_authorized_party_is_separate_from_self_declared_client_info() {
            let extensions = extensions_with_subject_and_client("alice", Some("oauth-client-123"));
            let client = connected_client_from_discovery(
                Some(Implementation::new("totally-not-the-oauth-client", "9.9.9")),
                &extensions,
                "http",
                false,
                "2026-01-01T00:00:00Z".to_string(),
            );

            assert_eq!(
                client.authorized_client_id.as_deref(),
                Some("oauth-client-123")
            );
            assert_eq!(
                client.client_name.as_deref(),
                Some("totally-not-the-oauth-client")
            );
        }
    }

    #[test]
    fn subscription_filter_requires_an_acknowledged_resource_uri() {
        let server = stateless_test_server(Default::default());
        let requested = SubscriptionFilter::builder()
            .tools_list_changed()
            .resource_subscriptions(vec![
                "ui://vendor/app".to_owned(),
                "lab://upstream/vendor/doc".to_owned(),
            ])
            .build();
        let accepted = server.accepted_subscription_filter(&requested).unwrap();
        assert_eq!(accepted.tools_list_changed, Some(true));
        assert!(accepted.resource_subscriptions.is_none());
    }

    #[tokio::test]
    async fn stateless_subscription_receives_catalog_notifications() {
        let peers = Default::default();
        let server = stateless_test_server(std::sync::Arc::clone(&peers));
        let (server_transport, client_transport) = tokio::io::duplex(64 * 1024);
        let server_handle = tokio::spawn(async move {
            let running = server.serve(server_transport).await.expect("server starts");
            running.waiting().await
        });
        let client_service = ()
            .serve_with_lifecycle(
                client_transport,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .expect("stateless client discovers server");

        let mut subscription = client_service
            .peer()
            .listen(
                SubscriptionFilter::builder()
                    .resources_list_changed()
                    .build(),
            )
            .await
            .expect("subscription is acknowledged");
        assert_eq!(peers.read().await.len(), 1);

        notify_catalog_peers(
            &peers,
            CatalogNotificationChanges::new(false, true, false),
            labby_runtime::catalog_notify::SOURCE_MCP_CALL_UPSTREAM,
        )
        .await;
        let notification = tokio::time::timeout(Duration::from_secs(5), subscription.next())
            .await
            .expect("catalog notification timed out")
            .expect("subscription remains healthy")
            .expect("catalog notification exists");
        assert!(matches!(
            notification,
            ServerNotification::ResourceListChangedNotification(_)
        ));

        subscription.cancel().await.expect("subscription cancels");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !peers.read().await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelled subscription is removed");
        let filter = SubscriptionFilter::builder()
            .resources_list_changed()
            .build();
        let mut original = client_service.peer().listen(filter.clone()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while peers.read().await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        // Fill the same owner's existing registrations without opening additional transports.
        let registered = peers.read().await[0].clone();
        peers.write().await.resize(8, registered.clone());
        let rejected = client_service.peer().listen(filter).await;
        let error = match rejected {
            Err(error) => error,
            Ok(mut stream) => tokio::time::timeout(Duration::from_secs(5), stream.next())
                .await
                .unwrap()
                .unwrap_err(),
        };
        assert!(
            matches!(error, rmcp::ServiceError::McpError(ref error) if error.data.as_ref().and_then(|data| data["kind"].as_str()) == Some("rate_limited")),
            "{error:?}"
        );
        // Server-side pruning uses this same cancellation signal to release listen().
        registered.target.cancel_subscription();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !peers.read().await.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("server cancellation releases every copy of this registration");
        tokio::time::timeout(Duration::from_secs(5), original.next())
            .await
            .expect("the server closes the cancelled stream")
            .ok();
        client_service.cancel().await.expect("client cancels");
        server_handle.abort();
    }

    #[test]
    fn concurrent_same_subject_conversations_cannot_claim_each_others_baseline() {
        let subject = Some("same-subject".to_string());
        let mut store = super::ToolContractBaselineStore::default();
        for conversation in ["conversation-a", "conversation-b"] {
            store.publish(
                subject.clone(),
                crate::mcp::catalog::ToolCatalogSnapshot::from_names(
                    std::iter::once(conversation.to_string()).collect(),
                ),
            );
        }

        assert_eq!(store.candidate_count(&subject), 2);
        assert!(
            store.claim_unambiguous(&subject).is_none(),
            "same-subject concurrent conversations must relist conservatively"
        );
        assert_eq!(store.candidate_count(&subject), 0);
    }

    #[test]
    fn baseline_store_evicts_oldest_subject_and_claims_single_candidate() {
        let mut store = super::ToolContractBaselineStore::default();
        let crowded = Some("crowded-subject".to_string());
        for index in 0..(super::MAX_TOOL_CONTRACTS_PER_SUBJECT + 3) {
            store.publish(
                crowded.clone(),
                crate::mcp::catalog::ToolCatalogSnapshot::from_names(
                    std::iter::once(format!("crowded-tool-{index}")).collect(),
                ),
            );
        }
        assert_eq!(
            store.candidate_count(&crowded),
            super::MAX_TOOL_CONTRACTS_PER_SUBJECT
        );
        for index in 0..=super::MAX_TOOL_CONTRACT_SUBJECTS {
            store.publish(
                Some(format!("subject-{index}")),
                crate::mcp::catalog::ToolCatalogSnapshot::from_names(
                    std::iter::once(format!("tool-{index}")).collect(),
                ),
            );
        }

        assert_eq!(store.subjects.len(), super::MAX_TOOL_CONTRACT_SUBJECTS);
        assert_eq!(store.candidate_count(&Some("subject-0".to_string())), 0);
        let newest = Some(format!("subject-{}", super::MAX_TOOL_CONTRACT_SUBJECTS));
        assert!(store.claim_unambiguous(&newest).is_some());
        assert_eq!(store.candidate_count(&newest), 0);
    }

    #[tokio::test]
    async fn subscription_catches_up_when_change_flushed_before_registration() {
        let peers = Default::default();
        let server = stateless_test_server(std::sync::Arc::clone(&peers));
        server.last_listed_tool_contract.write().await.publish(
            None,
            crate::mcp::catalog::ToolCatalogSnapshot::from_names(
                std::iter::once("tool-from-listed-contract-a".to_string()).collect(),
            ),
        );
        let (server_transport, client_transport) = tokio::io::duplex(64 * 1024);
        let server_handle = tokio::spawn(async move {
            let running = server.serve(server_transport).await.expect("server starts");
            running.waiting().await
        });
        let client_service = ()
            .serve_with_lifecycle(
                client_transport,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .expect("stateless client discovers server");
        let mut subscription = client_service
            .peer()
            .listen(SubscriptionFilter::builder().tools_list_changed().build())
            .await
            .expect("subscription is acknowledged");

        let notification = tokio::time::timeout(Duration::from_secs(5), subscription.next())
            .await
            .expect("catch-up notification timed out")
            .expect("subscription remains healthy")
            .expect("catch-up notification exists");
        assert!(matches!(
            notification,
            ServerNotification::ToolListChangedNotification(_)
        ));

        subscription.cancel().await.expect("subscription cancels");
        client_service.cancel().await.expect("client cancels");
        server_handle.abort();
    }
}
