//! Per-peer client-visible tool contract.
//!
//! A tools/list_changed notification is a statement about one subscription's
//! post-filter descriptor set. PeerContract retains the durable inputs needed
//! to rebuild that set after gateway state changes: route scope, caller class,
//! registry composition, and the current gateway manager.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::SystemTime;

use rmcp::model::Tool;

use crate::mcp::catalog::{
    CodeModeAppState, CodeModeVisibility, SERVER_LOGS_TOOL_NAME, ToolCatalogSnapshot,
};
use crate::mcp::permanent_tools::SkillLibraryDescriptorMode;
use crate::mcp::route_scope::McpRouteScope;
use crate::registry::ToolRegistry;

#[cfg(feature = "gateway")]
pub(crate) fn project_code_mode_description_upstreams(
    bound: bool,
    mut upstreams: Vec<CodeModeUpstreamDescription>,
) -> Vec<CodeModeUpstreamDescription> {
    if bound {
        upstreams.clear();
    }
    upstreams
}

#[cfg(feature = "gateway")]
use crate::mcp::bound_access::{
    ProjectAccessObservation, ProjectDiscoveryShadow, ProjectExecutionBinding,
    project_execution_binding,
};

#[cfg(feature = "gateway")]
use crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;
#[cfg(feature = "gateway")]
use crate::dispatch::gateway::manager::GatewayManager;
#[cfg(feature = "gateway")]
use crate::dispatch::upstream::pool::MAX_FLEET_TOOL_ROUTES;
#[cfg(feature = "gateway")]
use crate::dispatch::upstream::pool::UpstreamPool;
#[cfg(feature = "gateway")]
use crate::mcp::call_tool_codemode::CodeModeUpstreamDescription;
#[cfg(feature = "gateway")]
use crate::mcp::catalog::{
    ADD_SERVER_TOOL_NAME, CODE_MODE_READ_TOOL_NAME, CODE_MODE_UI_TOOL_NAME,
    GATEWAY_STATUS_TOOL_NAME, MCP_APP_TOOL_NAME, SETTINGS_TOOL_NAME,
};

// ── FR-2a (issue #210, lab-41e7m.5): single audience-free authorization gates ──
//
// One implementation of the MCP visibility/authorization predicates,
// consumed by both `LabMcpServer` (catalog.rs, live-request path) and
// `PeerContract` (stored-subscription path). Two hard constraints, from the
// 2026-08-05 engineering review:
//
// - AUDIENCE-FREE. `audience.admin_apps_visible` (or the request's
//   `admin_app_resources_visible`) must stay at the call sites: folding it in
//   here would silently grant admin apps to unprivileged callers, because
//   `catalog.rs` supplies `PeerCatalogAudience::default()` with
//   `admin_apps_visible: true`.
// - FREE FUNCTIONS over borrowed fields, not methods reached via
//   `self.peer_contract()` — constructing a `PeerContract` clones a deep
//   `McpRouteScope` on every builtin dispatch.

/// Route-local capability gate shared by live and stored MCP catalogs.
///
/// A loadout can allow the `skills` service name while independently turning
/// off the Skills capability. Treat that capability flag as part of service
/// visibility so the Artifact Library tool cannot bypass native
/// `skills/list`, `skills/get`, and `resources/read` gating.
pub(crate) fn route_allows_mcp_service(route_scope: &McpRouteScope, service: &str) -> bool {
    route_scope.allows_service(service) && (service != "skills" || route_scope.exposes_skills())
}

/// Whether `service` is exposed on the MCP surface for this route scope.
pub(crate) fn mcp_service_visible(
    registry: &ToolRegistry,
    route_scope: &McpRouteScope,
    service: &str,
) -> bool {
    if registry.service(service).is_some() && !registry.supports_mcp_dispatch(service) {
        return false;
    }
    route_allows_mcp_service(route_scope, service)
}

/// Native router tools a direct `tools/call` may still reach while Code Mode
/// hides raw tools. Stash must never be reached by a context-free broker or
/// synthetic peer. Atomic tools and upstream tools keep their separate gates.
///
/// This is wider than [`native_router_visible`] on purpose: a client that
/// cached an older catalog, or hard-codes `gateway`, keeps working after the
/// router leaves `tools/list` for the Code Mode `labby` namespace.
pub(crate) fn native_router_callable(
    visibility: CodeModeVisibility,
    service: &str,
    native_stash_caller: bool,
) -> bool {
    !visibility.hides_raw_tools()
        || matches!(service, "gateway" | "snippets" | SERVER_LOGS_TOOL_NAME)
        || (service == "stash" && native_stash_caller)
}

/// Caller facts that decide whether a native router is listed beside Code Mode.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct NativeRouterAudience {
    /// The caller holds a verified identity and read scope on a native transport.
    pub(crate) native_stash_caller: bool,
    /// The caller may run the full `codemode` tool on a route whose Code Mode
    /// serves the native `labby` namespace (no upstream allowlist, no Project
    /// binding), so every native router is reachable there with this request's
    /// own authority.
    pub(crate) code_mode_native_reachable: bool,
    /// The Server Logs MCP App UI is attached for this caller. A host renders
    /// an app only from a top-level tool, so `server_logs` stays listed then.
    pub(crate) server_logs_app_visible: bool,
}

/// Native router tools advertised on `tools/list` beside Code Mode.
///
/// Under the root Code Mode broker every native router is reached through the
/// Code Mode `labby` namespace instead, so none is listed for a caller that may
/// run `codemode`. Two exceptions remain:
/// - a caller that cannot reach the namespace keeps the routers it could call
///   before: without the execute scope `codemode_read` only runs explicitly
///   read-only tools, and an upstream-allowlisted or Project-bound route does
///   not serve the namespace;
/// - `server_logs` while its MCP App UI is attached.
///
/// The in-process peer mode has no gateway manager, so its Code Mode cannot
/// reach the `labby` namespace and it keeps the routers it could call.
pub(crate) fn native_router_visible(
    visibility: CodeModeVisibility,
    service: &str,
    audience: NativeRouterAudience,
) -> bool {
    if !native_router_callable(visibility, service, audience.native_stash_caller) {
        return false;
    }
    if !visibility.hides_raw_tools()
        || visibility == CodeModeVisibility::InProcessPeer
        || !audience.code_mode_native_reachable
    {
        return true;
    }
    service == SERVER_LOGS_TOOL_NAME && audience.server_logs_app_visible
}

/// Current gateway-wide visibility for Labby-owned MCP Apps other than Code Mode.
#[cfg(feature = "gateway")]
pub(crate) async fn mcp_apps_config(
    gateway_manager: Option<&GatewayManager>,
) -> labby_runtime::gateway_config::McpAppsConfig {
    match gateway_manager {
        Some(manager) => manager.mcp_apps_config().await,
        None => labby_runtime::gateway_config::McpAppsConfig::default(),
    }
}

/// Gateway-wide visibility of Labby-owned surfaces, read from one config version.
#[cfg(feature = "gateway")]
pub(crate) struct McpSurfaceVisibility {
    /// `codemode_ui` and the Code Mode inspector resources.
    pub(crate) code_mode_app_enabled: bool,
    /// The read-only `codemode_read` entry point.
    pub(crate) code_mode_read_tool_enabled: bool,
    pub(crate) mcp_apps: labby_runtime::gateway_config::McpAppsConfig,
}

/// Capture one coherent Labby-owned surface visibility snapshot for catalog building.
///
/// Manager-less in-process servers keep `codemode_read` enabled.
#[cfg(feature = "gateway")]
pub(crate) async fn mcp_app_visibility_snapshot(
    gateway_manager: Option<&GatewayManager>,
    fallback_code_mode_app_state: &CodeModeAppState,
) -> McpSurfaceVisibility {
    match gateway_manager {
        Some(manager) => {
            let config = manager.current_config().await;
            McpSurfaceVisibility {
                code_mode_app_enabled: config.code_mode.mcp_ui_enabled,
                code_mode_read_tool_enabled: config.code_mode.read_tool_enabled,
                mcp_apps: config.mcp_apps,
            }
        }
        None => McpSurfaceVisibility {
            code_mode_app_enabled: fallback_code_mode_app_state.is_enabled(),
            code_mode_read_tool_enabled: true,
            mcp_apps: labby_runtime::gateway_config::McpAppsConfig::default(),
        },
    }
}

/// Whether the current route can safely advertise and execute Add Server.
#[cfg(feature = "gateway")]
pub(crate) fn add_server_app_available(
    route_scope: &McpRouteScope,
    gateway_manager: Option<&GatewayManager>,
    registry: &ToolRegistry,
    apps: labby_runtime::gateway_config::McpAppsConfig,
) -> bool {
    if !apps.add_server {
        return false;
    }
    admin_gateway_app_available(route_scope, gateway_manager, registry)
}

/// Whether the current route can safely advertise live gateway status.
#[cfg(feature = "gateway")]
pub(crate) fn gateway_status_app_available(
    route_scope: &McpRouteScope,
    gateway_manager: Option<&GatewayManager>,
    registry: &ToolRegistry,
    apps: labby_runtime::gateway_config::McpAppsConfig,
) -> bool {
    if !apps.gateway_status {
        return false;
    }
    admin_gateway_app_available(route_scope, gateway_manager, registry)
}

#[cfg(feature = "gateway")]
fn admin_gateway_app_available(
    route_scope: &McpRouteScope,
    gateway_manager: Option<&GatewayManager>,
    registry: &ToolRegistry,
) -> bool {
    route_scope.allows_service("gateway")
        && gateway_manager.is_some()
        && registry.service("gateway").is_some()
}

/// Request-derived inputs that affect the descriptor set for one peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeerCatalogAudience {
    pub(crate) code_mode_read_allowed: bool,
    pub(crate) code_mode_execute_allowed: bool,
    pub(crate) admin_apps_visible: bool,
    pub(crate) native_stash_caller: bool,
    pub(crate) skill_library_management_visible: bool,
    pub(crate) skill_library_app_visible: bool,
    #[cfg(feature = "gateway")]
    pub(crate) session_messages_visible: bool,
    /// The client says that it draws A2UI.
    #[cfg(feature = "gateway")]
    pub(crate) draws_surfaces: bool,
    #[cfg(feature = "gateway")]
    pub(crate) oauth_subject: Option<String>,
    #[cfg(feature = "gateway")]
    pub(crate) project_listing: ProjectPeerListing,
}

/// Owned Project discovery state retained with a peer subscription.
///
/// A `Bound` value owns the same immutable transport/core evidence observed by
/// the request. It may therefore be re-evaluated after a catalog notification
/// without widening an opted-in failure into the legacy catalog.
#[cfg(feature = "gateway")]
#[derive(Clone)]
pub(crate) enum ProjectPeerListing {
    Legacy,
    Unavailable,
    Bound {
        transport: Arc<crate::mcp::bound_access::TransportBoundAccessContext>,
        snapshot_key: Arc<crate::mcp::runtime::ProjectShadowSnapshotKey>,
    },
}

#[cfg(feature = "gateway")]
impl std::fmt::Debug for ProjectPeerListing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Legacy => "Legacy",
            Self::Unavailable => "Unavailable",
            Self::Bound { .. } => "Bound",
        })
    }
}

#[cfg(feature = "gateway")]
impl PartialEq for ProjectPeerListing {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Legacy, Self::Legacy) | (Self::Unavailable, Self::Unavailable) => true,
            (
                Self::Bound {
                    snapshot_key: left, ..
                },
                Self::Bound {
                    snapshot_key: right,
                    ..
                },
            ) => left == right,
            _ => false,
        }
    }
}

#[cfg(feature = "gateway")]
impl Eq for ProjectPeerListing {}

#[cfg(feature = "gateway")]
impl ProjectPeerListing {
    pub(crate) fn from_extensions(extensions: &rmcp::model::Extensions) -> Self {
        match project_execution_binding(extensions, SystemTime::now()) {
            ProjectExecutionBinding::Legacy => Self::Legacy,
            ProjectExecutionBinding::Unavailable => Self::Unavailable,
            ProjectExecutionBinding::Bound { transport, .. } => {
                let Some(parts) = extensions.get::<axum::http::request::Parts>() else {
                    return Self::Unavailable;
                };
                match parts.extensions.get::<ProjectAccessObservation>() {
                    Some(ProjectAccessObservation::Bound(owned))
                        if std::ptr::eq(Arc::as_ptr(owned), transport) =>
                    {
                        match ProjectDiscoveryShadow::Bound(owned).snapshot_key(SystemTime::now()) {
                            Some(key) => Self::Bound {
                                transport: Arc::clone(owned),
                                snapshot_key: Arc::new(key),
                            },
                            None => Self::Unavailable,
                        }
                    }
                    _ => Self::Unavailable,
                }
            }
        }
    }

    fn shadow(&self) -> ProjectDiscoveryShadow<'_> {
        match self {
            Self::Legacy => ProjectDiscoveryShadow::Legacy,
            Self::Unavailable => ProjectDiscoveryShadow::Unavailable,
            Self::Bound { transport, .. } => ProjectDiscoveryShadow::Bound(transport),
        }
    }
}

impl Default for PeerCatalogAudience {
    fn default() -> Self {
        Self {
            code_mode_read_allowed: true,
            code_mode_execute_allowed: true,
            admin_apps_visible: true,
            native_stash_caller: false,
            skill_library_management_visible: false,
            skill_library_app_visible: false,
            #[cfg(feature = "gateway")]
            session_messages_visible: false,
            #[cfg(feature = "gateway")]
            draws_surfaces: false,
            #[cfg(feature = "gateway")]
            oauth_subject: Some(SHARED_GATEWAY_OAUTH_SUBJECT.to_string()),
            #[cfg(feature = "gateway")]
            project_listing: ProjectPeerListing::Legacy,
        }
    }
}

/// Everything a subscription's visible tool descriptors derive from.
#[derive(Clone)]
pub(crate) struct PeerContract {
    pub(crate) registry: Arc<ToolRegistry>,
    #[cfg(feature = "gateway")]
    pub(crate) gateway_manager: Option<Arc<GatewayManager>>,
    pub(crate) route_scope: McpRouteScope,
    /// Whether the optional `codemode_ui` MCP App surface is advertised. The
    /// text-only `codemode` executor and always-available `mcp_app` control tool
    /// never depend on the inspector switch.
    pub(crate) code_mode_app_state: CodeModeAppState,
    pub(crate) audience: PeerCatalogAudience,
}

#[cfg(test)]
thread_local! {
    pub(super) static CONTRACT_BUILD_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl PeerContract {
    /// Read again which upstreams are kept for administrators. A subscription
    /// outlives the request that opened it, and an upstream can be added,
    /// shared or no longer shared while it stays open.
    #[cfg(feature = "gateway")]
    pub(crate) async fn refresh_member_scope(&mut self) {
        if matches!(self.route_scope, McpRouteScope::MemberRoot { .. })
            && let Some(manager) = &self.gateway_manager
        {
            self.route_scope = McpRouteScope::member_root(manager).await;
        }
    }

    /// Sharing one build during a fanout requires the same live data sources
    /// and the same complete request-derived visibility inputs.
    pub(super) fn same_inputs(&self, other: &Self) -> bool {
        #[cfg(feature = "gateway")]
        if !matches!(
            (&self.gateway_manager, &other.gateway_manager),
            (None, None)
        ) && !self
            .gateway_manager
            .as_ref()
            .zip(other.gateway_manager.as_ref())
            .is_some_and(|(left, right)| Arc::ptr_eq(left, right))
        {
            return false;
        }
        Arc::ptr_eq(&self.registry, &other.registry)
            && self
                .code_mode_app_state
                .shares_state_with(&other.code_mode_app_state)
            && self.route_scope == other.route_scope
            && self.audience == other.audience
    }

    /// Version the mutable sources behind Tools pagination without walking the tool descriptors.
    pub(super) async fn tool_page_revision(&self, project_binding: Option<&str>) -> Option<String> {
        use sha2::{Digest as _, Sha256};
        let mut hash = Sha256::new();
        hash.update(project_binding.unwrap_or_default().as_bytes());
        hash.update([
            u8::from(self.code_mode_app_state.is_enabled()),
            u8::from(crate::config::process_code_mode_enabled()),
            u8::from(labby_runtime::mcp_extensions::enabled(
                labby_runtime::mcp_extensions::McpExtension::OpenAi,
            )),
        ]);
        #[cfg(feature = "gateway")]
        if let Some(manager) = &self.gateway_manager {
            hash.update(
                manager
                    .current_runtime_config_generation()
                    .fingerprint_bytes(),
            );
            hash.update(
                manager
                    .current_pool_publication_generation()
                    .fingerprint_bytes(),
            );
            if let Some(pool) = manager.current_pool_sync() {
                hash.update(
                    pool.published_tool_catalog()
                        .await
                        .ok()?
                        .generation()
                        .fingerprint_bytes(),
                );
                hash.update(
                    pool.published_resource_catalog()
                        .await
                        .ok()?
                        .generation()
                        .fingerprint_bytes(),
                );
                if let Some(subject) = &self.audience.oauth_subject {
                    for (name, identity, revision, epoch) in
                        pool.subject_tool_list_revisions(subject).await
                    {
                        hash.update(name.len().to_be_bytes());
                        hash.update(name.as_bytes());
                        hash.update(identity);
                        hash.update(revision.to_be_bytes());
                        for part in epoch.into_iter().flatten() {
                            hash.update(part.to_be_bytes());
                        }
                    }
                }
            }
        }
        Some(hex::encode(hash.finalize()))
    }

    /// Whether this peer's full `codemode` serves the native `labby`
    /// namespace. It does on a route that exposes Tools, has no upstream
    /// allowlist and no Project binding, for a caller with the execute scope,
    /// when the gateway serves the namespace (adapter wired, no configured
    /// upstream named `labby`). The Code Mode adapter
    /// registers the native context under exactly this predicate, so a native
    /// router leaves `tools/list` only when Code Mode can reach it.
    pub(crate) async fn code_mode_native_reachable(&self) -> bool {
        #[cfg(feature = "gateway")]
        {
            self.audience.code_mode_execute_allowed
                && self.route_scope.exposes_tools()
                && self.route_scope.is_root()
                && matches!(self.audience.project_listing, ProjectPeerListing::Legacy)
                && match self.gateway_manager.as_deref() {
                    Some(manager) => manager.code_mode_native_namespace_available().await,
                    None => false,
                }
        }
        #[cfg(not(feature = "gateway"))]
        {
            false
        }
    }

    /// Whether a Project binding, if there is one, admits Code Mode.
    #[cfg(feature = "gateway")]
    pub(super) fn project_admits_code_mode(&self) -> bool {
        let shadow = self.audience.project_listing.shadow();
        !matches!(shadow, ProjectDiscoveryShadow::Bound(_))
            || shadow.allows_code_mode_tools(SystemTime::now()) == Some(true)
    }

    /// Whether this peer is offered the tools of OpenAI's extensions. Calls
    /// check the same facts in `LabMcpServer::openai_visible`.
    #[cfg(feature = "gateway")]
    pub(crate) fn openai_tools_visible(&self) -> bool {
        super::openai::served_on(&self.registry, &self.route_scope)
            && self.audience.code_mode_read_allowed
            && matches!(self.audience.project_listing, ProjectPeerListing::Legacy)
    }

    /// Which Code Mode regime applies to this peer.
    pub(crate) async fn code_mode_visibility(&self) -> CodeModeVisibility {
        #[cfg(feature = "gateway")]
        {
            if !self.route_scope.exposes_code_mode() {
                return CodeModeVisibility::Raw;
            }
            let enabled = if let Some(manager) = &self.gateway_manager {
                manager.code_mode_enabled().await
            } else {
                false
            };
            if enabled {
                return CodeModeVisibility::RootSynthetic;
            }
            if self.gateway_manager.is_none() && crate::config::process_code_mode_enabled() {
                return CodeModeVisibility::InProcessPeer;
            }
        }
        CodeModeVisibility::Raw
    }

    #[cfg(feature = "gateway")]
    pub(crate) async fn current_upstream_pool(&self) -> Option<Arc<UpstreamPool>> {
        match &self.gateway_manager {
            Some(manager) => manager.current_pool().await,
            None => None,
        }
    }

    /// Make upstream tools known before building a raw tool contract. Callers
    /// skip this when Code Mode hides raw tools: the synthetic tool must stay
    /// available while upstreams are cold.
    ///
    /// Root peers have an unbounded upstream set that can contain slow or
    /// unhealthy servers, so they wait only for upstreams not contacted before
    /// and only within the MCP warm-up budget.
    #[cfg(feature = "gateway")]
    pub(crate) async fn ensure_raw_tools_ready(&self) {
        if self.route_scope.protected_upstreams().is_some() {
            self.ensure_protected_subset_tools().await;
        } else if self.route_scope.exposes_tools()
            && let Some(manager) = &self.gateway_manager
            && let Some(pool) = manager.current_pool().await
        {
            manager.ensure_tool_upstreams_ready(&pool).await;
        }
    }

    /// Resolve the finite non-OAuth upstream set named by a protected route
    /// before building that route's raw tool contract. A protected subset's
    /// allowlist is the complete advertised product surface, so returning an
    /// empty first catalog would make the route unusable until some unrelated
    /// operation happened to warm the same upstream.
    #[cfg(feature = "gateway")]
    async fn ensure_protected_subset_tools(&self) {
        let Some(allowed_upstreams) = self.route_scope.protected_upstreams() else {
            return;
        };
        let Some(manager) = &self.gateway_manager else {
            return;
        };
        let Some(pool) = manager.current_pool().await else {
            return;
        };
        manager
            .recheck_raw_tools(&pool, Some(allowed_upstreams))
            .await;
        let config = manager.current_config().await;
        let upstreams = config
            .upstream
            .into_iter()
            .filter(|upstream| {
                upstream.enabled
                    && upstream.oauth.is_none()
                    && allowed_upstreams.contains(&upstream.name)
            })
            .collect::<Vec<_>>();
        let concurrency = crate::dispatch::upstream::pool::upstream_discovery_concurrency(
            config.gateway.upstream_discovery_concurrency,
        );
        let route_scope = self.route_scope.label();
        use futures::StreamExt as _;
        let mut discoveries = futures::stream::iter(upstreams)
            .map(|upstream| {
                let pool = Arc::clone(&pool);
                async move {
                    let name = upstream.name.clone();
                    let result = pool.ensure_tools_for_upstream(&upstream, None, None).await;
                    (name, result)
                }
            })
            .buffer_unordered(concurrency);
        while let Some((upstream, result)) = discoveries.next().await {
            if let Err(error) = result {
                tracing::warn!(
                    surface = "mcp",
                    service = "labby",
                    action = "list_tools",
                    route_scope,
                    upstream,
                    error = %error,
                    "protected route upstream discovery failed"
                );
            }
        }
    }

    pub(crate) fn service_visible_on_mcp(&self, service: &str) -> bool {
        mcp_service_visible(&self.registry, &self.route_scope, service)
    }

    #[cfg(feature = "gateway")]
    fn add_server_app_available(&self, apps: labby_runtime::gateway_config::McpAppsConfig) -> bool {
        add_server_app_available(
            &self.route_scope,
            self.gateway_manager.as_deref(),
            &self.registry,
            apps,
        )
    }

    #[cfg(feature = "gateway")]
    fn gateway_status_app_available(
        &self,
        apps: labby_runtime::gateway_config::McpAppsConfig,
    ) -> bool {
        gateway_status_app_available(
            &self.route_scope,
            self.gateway_manager.as_deref(),
            &self.registry,
            apps,
        )
    }

    /// Enabled upstream namespaces and normalized hints rendered in Code
    /// Mode's descriptors. Descriptor hashing therefore catches a hint-only
    /// edit and subscription fanout can publish the new contract.
    #[cfg(feature = "gateway")]
    pub(crate) async fn code_mode_upstreams_for_description(
        &self,
    ) -> Vec<CodeModeUpstreamDescription> {
        let Some(manager) = &self.gateway_manager else {
            return Vec::new();
        };
        let mut upstreams = manager
            .code_mode_enabled_upstream_hints()
            .await
            .into_iter()
            .filter(|(name, _)| self.route_scope.allows_upstream(name))
            .map(|(name, hint)| CodeModeUpstreamDescription {
                name,
                hint: hint
                    .as_deref()
                    .and_then(labby_runtime::gateway_config::normalize_code_mode_hint),
                example: None,
            })
            .collect::<Vec<_>>();
        upstreams.sort_by(|a, b| a.name.cmp(&b.name));
        upstreams.dedup_by(|a, b| a.name == b.name);
        let names = upstreams
            .iter()
            .map(|upstream| upstream.name.clone())
            .collect::<std::collections::BTreeSet<_>>();
        if let Some((name, example)) = manager.code_mode_example_tool(&names).await
            && let Some(upstream) = upstreams.iter_mut().find(|upstream| upstream.name == name)
        {
            upstream.example = crate::mcp::call_tool_codemode::CodeModeExampleCall::from_tool(
                example.tool(),
                example.input_schema(),
            );
        }
        upstreams
    }

    #[cfg(feature = "gateway")]
    async fn route_scoped_oauth_upstream_configs(&self) -> Vec<crate::config::UpstreamConfig> {
        let Some(manager) = &self.gateway_manager else {
            return Vec::new();
        };
        let mut configs = manager.oauth_upstream_configs().await;
        configs.retain(|config| self.route_scope.allows_upstream(&config.name));
        configs
    }

    /// Exact, unpaginated descriptor set this peer would receive from
    /// tools/list, before cursor slicing. Collision and visibility rules mirror
    /// the handler; only request telemetry and pagination are omitted.
    pub(crate) async fn visible_tool_descriptors(&self) -> Vec<Tool> {
        #[cfg(feature = "gateway")]
        if matches!(
            self.audience.project_listing,
            ProjectPeerListing::Unavailable
        ) {
            return Vec::new();
        }
        #[cfg(feature = "gateway")]
        let project_shadow = self.audience.project_listing.shadow();
        #[cfg(feature = "gateway")]
        let project_started_at = SystemTime::now();

        let visibility = self.code_mode_visibility().await;
        let hide_raw_tools = visibility.hides_raw_tools();
        #[cfg(feature = "gateway")]
        let McpSurfaceVisibility {
            code_mode_app_enabled,
            code_mode_read_tool_enabled,
            mcp_apps: mcp_apps_config,
        } = mcp_app_visibility_snapshot(self.gateway_manager.as_deref(), &self.code_mode_app_state)
            .await;
        let mut descriptors = Vec::new();
        let mut builtin_names = HashSet::new();
        let mut advertised_names = HashSet::new();
        #[cfg(feature = "gateway")]
        if self.audience.session_messages_visible {
            descriptors.push(self.registry.permanent_tools().session_messages_tool());
            advertised_names.insert(super::session_messages::TOOL_NAME.to_owned());
        }
        let server_logs_app_visible = {
            #[cfg(feature = "gateway")]
            {
                self.audience.admin_apps_visible && mcp_apps_config.server_logs
            }
            #[cfg(not(feature = "gateway"))]
            {
                self.audience.admin_apps_visible
            }
        };
        #[cfg(feature = "gateway")]
        let skill_library_app_enabled = mcp_apps_config.skill_library;
        #[cfg(not(feature = "gateway"))]
        let skill_library_app_enabled = false;
        let skill_library_mode = if self.audience.skill_library_management_visible {
            SkillLibraryDescriptorMode::Management {
                app_visible: skill_library_app_enabled
                    && self.audience.skill_library_app_visible
                    && self.route_scope.exposes_resources(),
            }
        } else {
            SkillLibraryDescriptorMode::Hidden
        };

        let tool_projection_mode = self.registry.tool_projection_mode();
        let code_mode_native_reachable = self.code_mode_native_reachable().await;
        for service in self.registry.services() {
            if !skill_library_mode.exposes_service(service.name) {
                continue;
            }
            if self.service_visible_on_mcp(service.name) {
                #[cfg(feature = "gateway")]
                if matches!(project_shadow, ProjectDiscoveryShadow::Bound(_))
                    && project_shadow.allows_builtin_service_descriptor(service, project_started_at)
                        != Some(true)
                {
                    continue;
                }
                if tool_projection_mode.includes_router() {
                    builtin_names.insert(service.name.to_string());
                    if native_router_visible(
                        visibility,
                        service.name,
                        NativeRouterAudience {
                            native_stash_caller: self.audience.native_stash_caller,
                            code_mode_native_reachable,
                            server_logs_app_visible,
                        },
                    ) {
                        advertised_names.insert(service.name.to_string());
                        descriptors.push(self.registry.permanent_tools().builtin_service_tool(
                            service,
                            server_logs_app_visible,
                            skill_library_mode,
                        ));
                    }
                }
                if tool_projection_mode.includes_atomic() {
                    for action in service.actions {
                        let Some(tool) = self
                            .registry
                            .permanent_tools()
                            .atomic_action_tool(service, action)
                        else {
                            continue;
                        };
                        let name = tool.name.to_string();
                        builtin_names.insert(name.clone());
                        if !hide_raw_tools {
                            advertised_names.insert(name);
                            descriptors.push(tool);
                        }
                    }
                }
            }
        }
        #[cfg(feature = "gateway")]
        if visibility.exposes_synthetic_tools()
            && self.project_admits_code_mode()
            && (self.audience.code_mode_read_allowed || self.audience.code_mode_execute_allowed)
        {
            let upstreams = project_code_mode_description_upstreams(
                matches!(project_shadow, ProjectDiscoveryShadow::Bound(_)),
                self.code_mode_upstreams_for_description().await,
            );
            if self.audience.code_mode_read_allowed && code_mode_read_tool_enabled {
                let tool = self
                    .registry
                    .permanent_tools()
                    .code_mode_read_descriptor(&upstreams);
                advertised_names.insert(CODE_MODE_READ_TOOL_NAME.to_string());
                descriptors.push(tool);
            }

            if self.audience.code_mode_execute_allowed {
                // `codemode` is permanently text-only; the MCP App metadata lives on
                // the optional `codemode_ui` twin so disabling the app cannot remove
                // the execution entry point. Mirrors handlers_tools::list_tools.
                let tool = self
                    .registry
                    .permanent_tools()
                    .code_mode_descriptor(&upstreams);
                advertised_names.insert(tool.name.as_ref().to_string());
                descriptors.push(tool);

                if code_mode_app_enabled {
                    let tool = self
                        .registry
                        .permanent_tools()
                        .code_mode_ui_tool(&upstreams);
                    advertised_names.insert(CODE_MODE_UI_TOOL_NAME.to_string());
                    descriptors.push(tool);
                }
            }
        }

        #[cfg(feature = "gateway")]
        {
            let model_visible =
                self.route_scope.is_root() && self.audience.code_mode_execute_allowed;
            let callback_visible = self.audience.code_mode_read_allowed;
            if !self.registry.is_proxy_aggregate()
                && !matches!(project_shadow, ProjectDiscoveryShadow::Bound(_))
                && (model_visible || callback_visible)
            {
                let tool = self
                    .registry
                    .permanent_tools()
                    .mcp_app_tool(mcp_apps_config.manager && model_visible, model_visible);
                advertised_names.insert(MCP_APP_TOOL_NAME.to_string());
                descriptors.push(tool);
            }
        }

        #[cfg(feature = "gateway")]
        if self.audience.admin_apps_visible
            && self.add_server_app_available(mcp_apps_config)
            && (!matches!(project_shadow, ProjectDiscoveryShadow::Bound(_))
                || project_shadow.allows_builtin_service("gateway", project_started_at)
                    == Some(true))
        {
            let tool = self.registry.permanent_tools().add_server_tool();
            advertised_names.insert(ADD_SERVER_TOOL_NAME.to_string());
            descriptors.push(tool);
        }

        #[cfg(feature = "gateway")]
        if self.audience.admin_apps_visible
            && self.gateway_status_app_available(mcp_apps_config)
            && (!matches!(project_shadow, ProjectDiscoveryShadow::Bound(_))
                || project_shadow.allows_builtin_service("gateway", project_started_at)
                    == Some(true))
        {
            let tool = self.registry.permanent_tools().gateway_status_tool();
            advertised_names.insert(GATEWAY_STATUS_TOOL_NAME.to_string());
            descriptors.push(tool);
        }

        #[cfg(feature = "gateway")]
        if !self.registry.is_proxy_aggregate()
            && self.audience.admin_apps_visible
            && mcp_apps_config.settings
            && self.route_scope.allows_service("setup")
            && self.service_visible_on_mcp("setup")
            && (!matches!(project_shadow, ProjectDiscoveryShadow::Bound(_))
                || project_shadow.allows_builtin_service("setup", SystemTime::now()) == Some(true))
        {
            let tool = self.registry.permanent_tools().settings_tool();
            advertised_names.insert(SETTINGS_TOOL_NAME.to_string());
            descriptors.push(tool);
        }

        #[cfg(feature = "gateway")]
        if self.openai_tools_visible() {
            for tool in self.registry.permanent_tools().openai_tools() {
                advertised_names.insert(tool.name.to_string());
                descriptors.push(tool);
            }
        }

        #[cfg(feature = "gateway")]
        if self.route_scope.exposes_tools()
            && let Some(pool) = self.current_upstream_pool().await
        {
            let oauth_subject = if matches!(project_shadow, ProjectDiscoveryShadow::Bound(_)) {
                None
            } else {
                self.audience.oauth_subject.as_deref()
            };
            let oauth_configs = if oauth_subject.is_some() {
                self.route_scoped_oauth_upstream_configs().await
            } else {
                Vec::new()
            };
            let upstream_tools = if hide_raw_tools {
                if self.route_scope.exposes_resources() {
                    pool.cached_mcp_app_tools_allowed(
                        self.route_scope.allowed_upstreams(),
                        &oauth_configs,
                        oauth_subject,
                        MAX_FLEET_TOOL_ROUTES,
                    )
                    .await
                    .into_iter()
                    .map(|entry| (entry.upstream_name, entry.tool, entry.destructive))
                    .collect()
                } else {
                    Vec::new()
                }
            } else {
                pool.healthy_tools_allowed_as(self.route_scope.allowed_upstreams(), |entry| {
                    (
                        Arc::clone(&entry.upstream_name),
                        entry.tool.clone(),
                        entry.destructive,
                    )
                })
                .await
            };
            let surface_tools = Box::pin(crate::mcp::a2ui_extension::SurfaceTools::on_route(
                self.audience.draws_surfaces,
                &self.route_scope,
                self.gateway_manager.as_deref(),
            ))
            .await;
            for (upstream_name, tool, destructive) in upstream_tools {
                let Some(tool) = surface_tools.admit(&upstream_name, tool) else {
                    continue;
                };
                if upstream_name
                    .starts_with(labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX)
                {
                    continue;
                }
                if hide_raw_tools && !self.audience.code_mode_execute_allowed && destructive {
                    continue;
                }
                // Same read/execute ceiling as the wire listing.
                if !hide_raw_tools
                    && !self.audience.code_mode_execute_allowed
                    && !crate::mcp::context::upstream_tool_is_read_only(&tool)
                {
                    continue;
                }
                let descriptor = crate::mcp::permanent_tools::proxy_upstream_descriptor(
                    &self.registry,
                    &upstream_name,
                    tool.clone(),
                );
                let name = descriptor.name.as_ref();
                if matches!(project_shadow, ProjectDiscoveryShadow::Bound(_))
                    && project_shadow.allows_upstream_tool(
                        &upstream_name,
                        tool.name.as_ref(),
                        project_started_at,
                    ) != Some(true)
                {
                    continue;
                }
                if crate::mcp::permanent_tools::is_reserved_non_upstream_tool_name(name)
                    || builtin_names.contains(name)
                    || !advertised_names.insert(name.to_string())
                {
                    continue;
                }
                descriptors.push(descriptor);
            }

            if !hide_raw_tools && let Some(subject) = oauth_subject {
                for (upstream, tools) in pool
                    .cached_subject_scoped_tools_bounded(
                        &oauth_configs,
                        subject,
                        MAX_FLEET_TOOL_ROUTES,
                    )
                    .await
                {
                    for tool in tools {
                        let Some(tool) = surface_tools.admit(&upstream, tool) else {
                            continue;
                        };
                        let tool = crate::mcp::permanent_tools::proxy_upstream_descriptor(
                            &self.registry,
                            &upstream,
                            tool,
                        );
                        let name = tool.name.as_ref();
                        if (!self.audience.code_mode_execute_allowed
                            && !crate::mcp::context::upstream_tool_is_read_only(&tool))
                            || crate::mcp::permanent_tools::is_reserved_non_upstream_tool_name(name)
                            || builtin_names.contains(name)
                            || !advertised_names.insert(name.to_string())
                        {
                            continue;
                        }
                        descriptors.push(tool);
                    }
                }
            }
        }

        #[cfg(feature = "gateway")]
        if matches!(project_shadow, ProjectDiscoveryShadow::Bound(_))
            && project_shadow.snapshot_key(SystemTime::now()).is_none()
        {
            return Vec::new();
        }

        super::handlers_tools::apply_route_descriptor_gates(&self.route_scope, &mut descriptors);
        descriptors.sort_by(|left, right| left.name.cmp(&right.name));
        descriptors
    }

    pub(crate) async fn visible_contract(&self) -> ToolCatalogSnapshot {
        let descriptors = self.visible_tool_descriptors().await;
        ToolCatalogSnapshot::from_descriptors(&descriptors)
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "gateway")]
    use super::ProjectPeerListing;
    use super::{PeerCatalogAudience, PeerContract};
    use crate::mcp::route_scope::McpRouteScope;
    use crate::registry::ToolRegistry;
    use std::collections::BTreeMap;

    #[cfg(feature = "gateway")]
    #[test]
    fn bound_code_mode_descriptors_drop_all_live_config_hints() {
        let upstreams = vec![
            crate::mcp::call_tool_codemode::CodeModeUpstreamDescription {
                name: "same-name-live-config".to_string(),
                hint: Some("secret mutable hint".to_string()),
                example: None,
            },
        ];

        assert_eq!(
            super::project_code_mode_description_upstreams(false, upstreams.clone()),
            upstreams,
            "Legacy descriptors retain their existing live-config description"
        );
        assert!(
            super::project_code_mode_description_upstreams(true, upstreams).is_empty(),
            "Bound handler and PeerContract descriptors share the no-hints policy"
        );
    }
    use std::sync::Arc;

    #[test]
    fn native_router_callability_preserves_caller_bound_stash_boundary() {
        use super::{CodeModeVisibility, native_router_callable};
        for visibility in [
            CodeModeVisibility::Raw,
            CodeModeVisibility::RootSynthetic,
            CodeModeVisibility::InProcessPeer,
        ] {
            assert!(native_router_callable(visibility, "gateway", false));
            assert!(native_router_callable(visibility, "server_logs", false));
            assert!(native_router_callable(visibility, "stash", true));
            assert_eq!(
                native_router_callable(visibility, "stash", false),
                visibility == CodeModeVisibility::Raw
            );
            assert_eq!(
                native_router_callable(visibility, "doctor", true),
                visibility == CodeModeVisibility::Raw
            );
            assert_eq!(
                native_router_callable(visibility, "stash.save_text", true),
                visibility == CodeModeVisibility::Raw,
                "atomic tools retain their own gate"
            );
        }
    }

    #[test]
    fn root_code_mode_lists_no_native_router_for_an_execute_caller() {
        use super::{CodeModeVisibility, NativeRouterAudience, native_router_visible};
        let execute = NativeRouterAudience {
            native_stash_caller: true,
            code_mode_native_reachable: true,
            server_logs_app_visible: false,
        };
        for service in ["gateway", "snippets", "server_logs", "stash", "doctor"] {
            assert!(
                !native_router_visible(CodeModeVisibility::RootSynthetic, service, execute),
                "{service} is reached through the Code Mode labby namespace"
            );
            assert!(
                native_router_visible(CodeModeVisibility::Raw, service, execute),
                "raw mode lists every router"
            );
        }
        // An attached MCP App renders only from its own top-level tool.
        assert!(native_router_visible(
            CodeModeVisibility::RootSynthetic,
            "server_logs",
            NativeRouterAudience {
                server_logs_app_visible: true,
                ..execute
            },
        ));
        // A read-only caller cannot reach the namespace through codemode_read,
        // so it keeps the routers it could call before.
        let read_only = NativeRouterAudience {
            code_mode_native_reachable: false,
            ..execute
        };
        for service in ["gateway", "snippets", "server_logs", "stash"] {
            assert!(native_router_visible(
                CodeModeVisibility::RootSynthetic,
                service,
                read_only
            ));
        }
        assert!(!native_router_visible(
            CodeModeVisibility::RootSynthetic,
            "doctor",
            read_only
        ));
        // The in-process peer has no gateway manager to serve the namespace.
        assert!(native_router_visible(
            CodeModeVisibility::InProcessPeer,
            "gateway",
            execute
        ));
    }

    fn contract(route_scope: McpRouteScope) -> PeerContract {
        PeerContract {
            registry: Arc::new(ToolRegistry::default()),
            #[cfg(feature = "gateway")]
            gateway_manager: None,
            route_scope,
            code_mode_app_state: Default::default(),
            audience: PeerCatalogAudience::default(),
        }
    }

    #[tokio::test]
    async fn restricted_contract_without_gateway_is_a_real_descriptor_hash() {
        let snapshot = contract(McpRouteScope::protected_subset(
            "descriptor-hash-test",
            std::iter::empty::<&str>(),
            std::iter::empty::<&str>(),
            false,
        ))
        .visible_contract()
        .await;
        #[cfg(feature = "gateway")]
        assert!(snapshot.tools.contains(super::MCP_APP_TOOL_NAME));
        #[cfg(not(feature = "gateway"))]
        assert!(snapshot.tools.is_empty());
        assert_ne!(snapshot.contract_hash, [0; 32]);
    }

    #[tokio::test]
    async fn route_scope_is_part_of_descriptor_collection() {
        let root = contract(McpRouteScope::Root).visible_contract().await;
        let scoped = contract(McpRouteScope::protected_subset(
            "ops",
            ["unifi"],
            ["gateway"],
            false,
        ))
        .visible_contract()
        .await;
        assert!(scoped.tools.is_subset(&root.tools));
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn unavailable_project_contract_is_terminal_and_non_enumerating() {
        let mut contract = contract(McpRouteScope::Root);
        contract.audience.project_listing = ProjectPeerListing::Unavailable;

        let snapshot = contract.visible_contract().await;

        assert!(snapshot.tools.is_empty());
        assert_ne!(snapshot.contract_hash, [0; 32]);
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn explicit_legacy_project_contract_preserves_the_default_contract() {
        let default = contract(McpRouteScope::Root).visible_contract().await;
        let mut explicit = contract(McpRouteScope::Root);
        explicit.audience.project_listing = ProjectPeerListing::Legacy;

        assert_eq!(explicit.visible_contract().await, default);
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn cold_oauth_peer_contract_does_not_connect_upstream() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("address");
        let upstream = crate::config::UpstreamConfig {
            secret_env: Default::default(),
            display_name: None,
            lifecycle: None,
            enabled: true,
            name: "cold-oauth-contract".to_string(),
            url: Some(format!("http://{address}/mcp")),
            transport: None,
            socket_path: None,
            headers: Default::default(),
            headers_env: Default::default(),
            agent_host_url: None,
            bearer_token_env: None,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            proxy_resources: false,
            proxy_prompts: false,
            proxy_skills: false,
            proxy_apps: false,
            share_with_members: false,
            expose_tools: None,
            expose_resources: None,
            expose_prompts: None,
            expose_skills: None,
            code_mode_hint: None,
            oauth: Some(crate::config::UpstreamOauthConfig {
                mode: crate::config::UpstreamOauthMode::AuthorizationCodePkce,
                registration: crate::config::UpstreamOauthRegistration::Preregistered {
                    client_id: "client-id".to_string(),
                    client_secret_env: None,
                },
                scopes: None,
                credential: Default::default(),
                additional_endpoint_origins: vec![],
                prefer_client_metadata_document: None,
            }),
            imported_from: None,
            priority: 1.0,
        };
        let pool = Arc::new(crate::dispatch::upstream::pool::UpstreamPool::new());
        let runtime = crate::dispatch::gateway::manager::GatewayRuntimeHandle::default();
        runtime.swap(Some(pool)).await;
        let manager = Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                std::path::PathBuf::from("config.toml"),
                runtime,
            ),
        );
        manager
            .seed_config_unchecked_for_tests(
                crate::config::LabConfig {
                    upstream: vec![upstream],
                    ..crate::config::LabConfig::default()
                }
                .to_gateway_config(),
            )
            .await;
        let peer_contract = PeerContract {
            registry: Arc::new(ToolRegistry::default()),
            gateway_manager: Some(manager),
            route_scope: McpRouteScope::Root,
            code_mode_app_state: Default::default(),
            audience: PeerCatalogAudience {
                code_mode_read_allowed: false,
                code_mode_execute_allowed: false,
                admin_apps_visible: false,
                native_stash_caller: false,
                skill_library_management_visible: false,
                skill_library_app_visible: false,
                session_messages_visible: false,
                draws_surfaces: false,
                oauth_subject: Some("reader".to_string()),
                project_listing: ProjectPeerListing::Legacy,
            },
        };

        tokio::time::timeout(
            std::time::Duration::from_millis(250),
            peer_contract.visible_contract(),
        )
        .await
        .expect("peer contract must return from cached state");
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
                .await
                .is_err(),
            "peer contract rebuild must not cold-connect an OAuth upstream"
        );
    }
}
