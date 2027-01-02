//! Runtime tool registry. Services register themselves here during
//! startup; the MCP server walks the registry to expose tools and the
//! catalog module walks it to produce discovery docs.

use labby_primitives::action::ActionSpec;
use labby_primitives::plugin::PluginMeta;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dispatch::error::ToolError;

static RUNTIME_BUILT_IN_UPSTREAM_APIS_ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_runtime_built_in_upstream_apis_enabled(enabled: bool) {
    RUNTIME_BUILT_IN_UPSTREAM_APIS_ENABLED.store(enabled, Ordering::Relaxed);
}

#[must_use]
#[allow(dead_code)]
pub fn runtime_built_in_upstream_apis_enabled() -> bool {
    RUNTIME_BUILT_IN_UPSTREAM_APIS_ENABLED.load(Ordering::Relaxed)
}

/// A dispatch function pointer: takes an owned action name and params,
/// returns a boxed future resolving to `Result<Value, ToolError>`.
pub type DispatchFn =
    fn(String, Value) -> Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send>>;

/// Wrap an `async fn(&str, Value) -> Result<Value, ToolError>` into a [`DispatchFn`].
///
/// Bridges the `&str`-taking dispatch signatures into the owned-`String`
/// function pointer stored in the registry.
macro_rules! dispatch_fn {
    ($f:path) => {
        |action: String,
         params: serde_json::Value|
         -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<serde_json::Value, $crate::dispatch::error::ToolError>,
                    > + Send,
            >,
        > { Box::pin(async move { $f(&action, params).await }) }
    };
}

/// Metadata the registry keeps about each registered service.
#[derive(Clone)]
pub struct RegisteredService {
    /// Service / tool name.
    pub name: &'static str,
    /// Short description from `PluginMeta::description`.
    pub description: &'static str,
    /// Category slug.
    pub category: &'static str,
    /// Runtime policy class used for global service filtering.
    pub kind: RegisteredServiceKind,
    /// Implementation status: `"available"` (actions populated) or `"stub"` (empty actions).
    ///
    /// Agents reading `lab://catalog` should filter on `status == "available"` to find
    /// callable services. A `"stub"` entry means the service is compiled in but not yet
    /// dispatching — calls will return `unknown_action`.
    pub status: &'static str,
    /// Actions exposed by this service.
    pub actions: &'static [ActionSpec],
    /// Dispatch function for routing action calls.
    pub dispatch: DispatchFn,
}

impl std::fmt::Debug for RegisteredService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredService")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("category", &self.category)
            .field("kind", &self.kind)
            .field("actions", &self.actions)
            .finish_non_exhaustive()
    }
}

impl RegisteredService {
    /// Construct a local/bootstrap/operator service registration.
    #[must_use]
    pub const fn bootstrap_operator(
        name: &'static str,
        description: &'static str,
        category: &'static str,
        actions: &'static [ActionSpec],
        dispatch: DispatchFn,
    ) -> Self {
        Self {
            name,
            description,
            category,
            kind: RegisteredServiceKind::BootstrapOperator,
            status: if actions.is_empty() {
                "stub"
            } else {
                "available"
            },
            actions,
            dispatch,
        }
    }

    /// Construct a service that proxies a built-in upstream HTTP API.
    #[must_use]
    pub const fn built_in_upstream_api(
        name: &'static str,
        description: &'static str,
        category: &'static str,
        actions: &'static [ActionSpec],
        dispatch: DispatchFn,
    ) -> Self {
        Self {
            name,
            description,
            category,
            kind: RegisteredServiceKind::BuiltInUpstreamApi,
            status: if actions.is_empty() {
                "stub"
            } else {
                "available"
            },
            actions,
            dispatch,
        }
    }
}

/// Runtime policy classification for registered services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisteredServiceKind {
    /// Local/bootstrap/operator surfaces that do not proxy a built-in upstream API.
    BootstrapOperator,
    /// Built-in integrations that call an external service API.
    BuiltInUpstreamApi,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DispatchCapability {
    ContextFree,
    CallerBound,
}

/// Which shapes of Labby's own services `tools/list` publishes.
#[allow(dead_code)] // Atomic-only mode is retained for staged host rollout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ToolProjectionMode {
    #[default]
    Router,
    #[allow(
        dead_code,
        reason = "atomic-only rollout is reserved while both modes coexist"
    )]
    Atomic,
    Both,
}

impl ToolProjectionMode {
    #[must_use]
    pub(crate) const fn includes_router(self) -> bool {
        matches!(self, Self::Router | Self::Both)
    }

    #[must_use]
    pub(crate) const fn includes_atomic(self) -> bool {
        matches!(self, Self::Atomic | Self::Both)
    }
}

/// Collection of registered services, built at startup.
#[derive(Clone, Debug, Default)]
pub struct ToolRegistry {
    services: Vec<RegisteredService>,
    action_names: Vec<&'static str>,
    dispatch_capabilities: Vec<(&'static str, DispatchCapability)>,
    tool_projection_mode: ToolProjectionMode,
    proxy_aggregate: bool,
}

impl ToolRegistry {
    /// Create an empty registry.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            services: Vec::new(),
            action_names: Vec::new(),
            dispatch_capabilities: Vec::new(),
            tool_projection_mode: ToolProjectionMode::Router,
            proxy_aggregate: false,
        }
    }

    /// Compose an upstream-only registry for the proxy's private stdio aggregator.
    pub(crate) const fn proxy_aggregate() -> Self {
        let mut registry = Self::new();
        registry.proxy_aggregate = true;
        registry
    }

    pub(crate) const fn is_proxy_aggregate(&self) -> bool {
        self.proxy_aggregate
    }

    /// Register a service. Duplicates are ignored (first registration wins).
    ///
    /// # Panics (debug builds only)
    ///
    /// Panics if `service.status` is inconsistent with `service.actions.len()`:
    /// - `status == "available"` requires at least one action.
    /// - `status == "stub"` requires an empty action slice.
    pub fn register(&mut self, service: RegisteredService) {
        self.register_with_capability(service, DispatchCapability::ContextFree);
    }

    /// Register a service whose actions require transport-resolved caller
    /// identity and therefore must never use the context-free dispatcher.
    pub fn register_caller_bound(&mut self, service: RegisteredService) {
        self.register_with_capability(service, DispatchCapability::CallerBound);
    }

    fn register_with_capability(
        &mut self,
        service: RegisteredService,
        capability: DispatchCapability,
    ) {
        debug_assert!(
            service.status == "available" || service.status == "stub",
            "service '{}': unknown status '{}'; expected \"available\" or \"stub\"",
            service.name,
            service.status,
        );
        debug_assert!(
            (service.status == "available") == !service.actions.is_empty(),
            "service '{}': status '{}' is inconsistent with actions.len() == {}; \
             'available' requires non-empty ACTIONS, 'stub' requires empty ACTIONS",
            service.name,
            service.status,
            service.actions.len(),
        );
        if self.services.iter().any(|s| s.name == service.name) {
            return;
        }

        for action in service.actions {
            if let Err(index) = self.action_names.binary_search(&action.name) {
                self.action_names.insert(index, action.name);
            }
        }
        self.dispatch_capabilities.push((service.name, capability));
        self.services.push(service);
    }

    /// Borrow the current service list.
    #[must_use]
    pub fn services(&self) -> &[RegisteredService] {
        &self.services
    }

    #[must_use]
    pub(crate) const fn tool_projection_mode(&self) -> ToolProjectionMode {
        self.tool_projection_mode
    }

    pub(crate) fn set_tool_projection_mode(&mut self, mode: ToolProjectionMode) {
        self.tool_projection_mode = mode;
    }

    /// Borrow the cached sorted unique action-name list.
    #[must_use]
    pub fn action_names(&self) -> &[&'static str] {
        &self.action_names
    }

    /// Return cached action-name completions matching `prefix`.
    ///
    /// The cache is sorted and deduplicated during registration, so completion does not collect,
    /// sort, or deduplicate action names on the request path.
    #[must_use]
    pub fn action_name_completions(&self, prefix: &str) -> Vec<String> {
        let action_names = self.action_names();
        let start = action_names.partition_point(|candidate| *candidate < prefix);

        action_names[start..]
            .iter()
            .take_while(|candidate| candidate.starts_with(prefix))
            .map(|candidate| (*candidate).to_string())
            .collect()
    }

    /// Look up one registered service by name.
    #[must_use]
    pub fn service(&self, name: &str) -> Option<&RegisteredService> {
        self.services.iter().find(|service| service.name == name)
    }

    #[must_use]
    pub fn dispatch_capability(&self, name: &str) -> Option<DispatchCapability> {
        self.dispatch_capabilities
            .iter()
            .find_map(|(service, capability)| (*service == name).then_some(*capability))
    }

    #[must_use]
    pub fn supports_context_free_dispatch(&self, name: &str) -> bool {
        self.dispatch_capability(name) == Some(DispatchCapability::ContextFree)
    }

    #[must_use]
    pub fn supports_mcp_dispatch(&self, name: &str) -> bool {
        matches!(
            self.dispatch_capability(name),
            Some(DispatchCapability::ContextFree | DispatchCapability::CallerBound)
        )
    }

    #[must_use]
    pub(crate) fn resolve_atomic_action(
        &self,
        tool_name: &str,
    ) -> Option<(&RegisteredService, &ActionSpec)> {
        if !self.tool_projection_mode.includes_atomic() {
            return None;
        }
        self.services.iter().find_map(|service| {
            if !self.supports_context_free_dispatch(service.name) {
                return None;
            }
            let action_name = tool_name.strip_prefix(service.name)?.strip_prefix('.')?;
            service
                .actions
                .iter()
                .find(|action| action.name == action_name && action.output_schema.is_some())
                .map(|action| (service, action))
        })
    }
}

// === labby-gateway in-process peer seam ===
//
// The standalone `labby-gateway` upstream pool registers built-in lab services as
// in-process upstream peers without depending on this crate's registry types.
// It does that through the `InProcessService` / `InProcessServiceRegistry`
// traits; we implement them here for `RegisteredService` / `ToolRegistry` so the
// gateway pool can enumerate services and hand each one back to the
// product composition connector (which downcasts via `as_any`).

#[cfg(feature = "gateway")]
impl labby_gateway::registry::InProcessService for RegisteredService {
    fn service_name(&self) -> &'static str {
        self.name
    }

    fn has_actions(&self) -> bool {
        !self.actions.is_empty()
    }

    fn as_any(self: Box<Self>) -> Box<dyn std::any::Any + Send> {
        self
    }
}

#[cfg(feature = "gateway")]
impl labby_gateway::registry::InProcessServiceRegistry for ToolRegistry {
    fn in_process_services(&self) -> Vec<Box<dyn labby_gateway::registry::InProcessService>> {
        self.services
            .iter()
            // A serialized in-process peer cannot carry host-local caller
            // identity by construction. Caller-bound adapters stay on the
            // authenticated outer MCP surface instead of being silently
            // downgraded to their context-free fallback.
            .filter(|service| self.supports_context_free_dispatch(service.name))
            .cloned()
            .map(
                |service| -> Box<dyn labby_gateway::registry::InProcessService> {
                    Box::new(service)
                },
            )
            .collect()
    }
}

// === labby-gateway service-registry seam ===
//
// The gateway manager needs read-only access to the host registry: the set of
// registered service names, each service's actions, and the `&'static PluginMeta`
// for a service. It depends only on the `GatewayServiceRegistry` trait (a
// supertrait of `InProcessServiceRegistry`); we implement it here for
// `ToolRegistry` and inject it at manager construction.
#[cfg(feature = "gateway")]
impl labby_gateway::gateway::service_registry::GatewayServiceRegistry for ToolRegistry {
    fn service_names(&self) -> Vec<&'static str> {
        self.services.iter().map(|service| service.name).collect()
    }

    fn contains_service(&self, name: &str) -> bool {
        self.service(name).is_some()
    }

    fn service_description(&self, name: &str) -> Option<&'static str> {
        self.service(name).map(|service| service.description)
    }

    fn service_actions(
        &self,
        name: &str,
    ) -> Option<Vec<labby_gateway::gateway::service_registry::ServiceActionInfo>> {
        self.service(name).map(|service| {
            service
                .actions
                .iter()
                .map(
                    |action| labby_gateway::gateway::service_registry::ServiceActionInfo {
                        name: action.name,
                        description: action.description,
                        destructive: action.destructive,
                        requires_admin: action.requires_admin,
                    },
                )
                .collect()
        })
    }

    fn service_meta(&self, name: &str) -> Option<&'static PluginMeta> {
        service_meta(name)
    }
}

#[must_use]
#[cfg(test)]
pub fn is_built_in_upstream_api_service(service: &str) -> bool {
    build_default_registry()
        .service(service)
        .is_some_and(|service| service.kind == RegisteredServiceKind::BuiltInUpstreamApi)
}

#[must_use]
pub fn built_in_upstream_api_services(registry: &ToolRegistry) -> Vec<&'static str> {
    registry
        .services()
        .iter()
        .filter_map(|service| {
            (service.kind == RegisteredServiceKind::BuiltInUpstreamApi).then_some(service.name)
        })
        .collect()
}

#[must_use]
pub fn bootstrap_operator_services(registry: &ToolRegistry) -> Vec<&'static str> {
    registry
        .services()
        .iter()
        .filter_map(|service| {
            (service.kind == RegisteredServiceKind::BootstrapOperator).then_some(service.name)
        })
        .collect()
}

#[must_use]
pub fn filter_built_in_upstream_apis(registry: ToolRegistry, enabled: bool) -> ToolRegistry {
    if enabled {
        return registry;
    }

    let mut filtered = ToolRegistry::new();
    for service in registry.services() {
        if service.kind == RegisteredServiceKind::BootstrapOperator {
            match registry.dispatch_capability(service.name) {
                Some(DispatchCapability::CallerBound) => {
                    filtered.register_caller_bound(service.clone());
                }
                _ => filtered.register(service.clone()),
            }
        }
    }
    filtered
}

/// Build a registry with every feature-enabled service registered.
///
/// This is the single place feature flags gate MCP tool availability.
/// Service entries are added in alphabetical order as services come
/// online.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn build_default_registry() -> ToolRegistry {
    build_registry(true)
}

/// Build a registry for static metadata projections.
///
/// Unlike [`build_default_registry`], this includes compile-time services whose
/// runtime registration depends on local operator configuration. Generated docs
/// must describe the compiled surface without reading local env/config state.
#[must_use]
#[allow(dead_code)]
pub fn build_docs_registry() -> ToolRegistry {
    build_registry(false)
}

#[allow(clippy::too_many_lines)]
fn build_registry(apply_runtime_conditions: bool) -> ToolRegistry {
    #[cfg(not(feature = "lab-admin"))]
    let _ = apply_runtime_conditions;
    let mut reg = ToolRegistry::new();

    // Caller-bound services need a host-established identity and authority
    // ceiling; the registry entry only serves `help`/`schema` and denies the
    // rest. Both the HTTP adapter and the MCP caller-bound path bind them.
    reg.register_caller_bound(RegisteredService::bootstrap_operator(
        "access",
        "Manage teams, memberships, invitations, and project assignments",
        "administration",
        crate::dispatch::access::ACTIONS,
        dispatch_fn!(crate::dispatch::access::dispatch_unbound),
    ));

    reg.register(RegisteredService::bootstrap_operator(
        "browser",
        "Bridge browser-native WebMCP tools into Labby",
        "bootstrap",
        crate::dispatch::browser::ACTIONS,
        dispatch_fn!(crate::dispatch::browser::dispatch),
    ));

    #[cfg(feature = "gateway")]
    reg.register(RegisteredService {
        name: "gateway",
        description: "Manage proxied upstream MCP gateways",
        category: "bootstrap",
        kind: RegisteredServiceKind::BootstrapOperator,
        status: "available",
        actions: crate::dispatch::gateway::ACTIONS,
        dispatch: dispatch_fn!(crate::dispatch::gateway::dispatch),
    });

    // doctor is always-on (bootstrap utility; no feature flag).
    {
        let meta = crate::dispatch::doctor::META;
        reg.register(RegisteredService {
            name: meta.name,
            description: meta.description,
            category: category_slug(meta.category),
            kind: registered_service_kind(meta.name, meta.category),
            status: "available",
            actions: crate::dispatch::doctor::ACTIONS,
            dispatch: dispatch_fn!(crate::dispatch::doctor::dispatch),
        });
    }
    // setup is always-on (Bootstrap orchestrator; no feature flag).
    {
        let meta = crate::dispatch::setup::META;
        reg.register(RegisteredService {
            name: meta.name,
            description: meta.description,
            category: category_slug(meta.category),
            kind: registered_service_kind(meta.name, meta.category),
            status: "available",
            actions: crate::dispatch::setup::ACTIONS,
            dispatch: dispatch_fn!(crate::dispatch::setup::dispatch),
        });
    }

    #[cfg(feature = "skills")]
    reg.register_caller_bound(RegisteredService::bootstrap_operator(
        crate::dispatch::artifacts::META.name,
        crate::dispatch::artifacts::META.description,
        "bootstrap",
        crate::dispatch::artifacts::ACTIONS,
        dispatch_fn!(crate::dispatch::artifacts::dispatch),
    ));

    #[cfg(feature = "gateway")]
    reg.register(RegisteredService::bootstrap_operator(
        "snippets",
        "Manage executable Code Mode snippets",
        "bootstrap",
        crate::dispatch::snippets::ACTIONS,
        dispatch_fn!(crate::dispatch::snippets::dispatch),
    ));

    {
        let meta = crate::dispatch::server_logs::META;
        reg.register(RegisteredService {
            name: meta.name,
            description: meta.description,
            category: category_slug(meta.category),
            kind: registered_service_kind(meta.name, meta.category),
            status: "available",
            actions: crate::dispatch::server_logs::ACTIONS,
            dispatch: dispatch_fn!(crate::dispatch::server_logs::dispatch),
        });
    }

    // The relay's public callback routes are always compiled in, so is this.
    {
        let meta = crate::dispatch::oauth_relay::META;
        reg.register(RegisteredService {
            name: meta.name,
            description: meta.description,
            category: category_slug(meta.category),
            kind: registered_service_kind(meta.name, meta.category),
            status: "available",
            actions: crate::dispatch::oauth_relay::ACTIONS,
            dispatch: dispatch_fn!(crate::dispatch::oauth_relay::dispatch),
        });
    }

    #[cfg(feature = "skills")]
    {
        let meta = crate::dispatch::skill_sources::META;
        reg.register(RegisteredService {
            name: meta.name,
            description: meta.description,
            category: category_slug(meta.category),
            kind: registered_service_kind(meta.name, meta.category),
            status: "available",
            actions: crate::dispatch::skill_sources::ACTIONS,
            dispatch: dispatch_fn!(crate::dispatch::skill_sources::dispatch),
        });
    }

    #[cfg(feature = "gateway")]
    {
        let meta = crate::dispatch::a2ui::META;
        reg.register(RegisteredService {
            name: meta.name,
            description: meta.description,
            category: category_slug(meta.category),
            kind: registered_service_kind(meta.name, meta.category),
            status: "available",
            actions: crate::dispatch::a2ui::ACTIONS,
            dispatch: dispatch_fn!(crate::dispatch::a2ui::dispatch),
        });
    }

    #[cfg(feature = "gateway")]
    {
        let meta = crate::dispatch::discover::META;
        reg.register(RegisteredService {
            name: meta.name,
            description: meta.description,
            category: category_slug(meta.category),
            kind: registered_service_kind(meta.name, meta.category),
            status: "available",
            actions: crate::dispatch::discover::ACTIONS,
            dispatch: dispatch_fn!(crate::dispatch::discover::dispatch),
        });
    }

    reg.register_caller_bound(RegisteredService::bootstrap_operator(
        crate::dispatch::memory::META.name,
        crate::dispatch::memory::META.description,
        category_slug(crate::dispatch::memory::META.category),
        crate::dispatch::memory::ACTIONS,
        dispatch_fn!(crate::dispatch::memory::dispatch),
    ));

    #[cfg(feature = "lab-admin")]
    if !apply_runtime_conditions || lab_admin_enabled() {
        reg.register(RegisteredService {
            name: "lab_admin",
            description: "Internal onboarding audit tool",
            category: "bootstrap",
            kind: RegisteredServiceKind::BootstrapOperator,
            status: "available",
            actions: crate::dispatch::lab_admin::ACTIONS,
            dispatch: dispatch_fn!(crate::dispatch::lab_admin::dispatch),
        });
    }

    // Static documentation describes every compiled product surface and must
    // not drift with the host that generated it. The live registry remains
    // fail-closed on platforms without descriptor-relative filesystem support.
    if !apply_runtime_conditions || cfg!(target_os = "linux") {
        reg.register_caller_bound(RegisteredService::bootstrap_operator(
            crate::dispatch::file_stash::META.0,
            crate::dispatch::file_stash::META.1,
            crate::dispatch::file_stash::META.2,
            crate::dispatch::file_stash::ACTIONS,
            dispatch_fn!(crate::dispatch::file_stash::dispatch),
        ));
    }

    reg
}

#[must_use]
pub fn service_meta(name: &str) -> Option<&'static PluginMeta> {
    let _ = name;
    None
}

/// Returns `true` when admin is enabled via `LABBY_ADMIN_ENABLED=1` env var
/// or `admin.enabled = true` in config.toml (env var takes precedence).
#[cfg(feature = "lab-admin")]
fn lab_admin_enabled() -> bool {
    // Env var overrides config.toml.
    if let Ok(value) = std::env::var("LABBY_ADMIN_ENABLED") {
        return value == "1";
    }
    // Fall back to config.toml — load is cheap (cached by the OS) and this
    // runs once at startup.
    crate::config::toml_candidates()
        .and_then(|paths| crate::config::load_toml(&paths))
        .map(|cfg| cfg.admin.enabled)
        .unwrap_or(false)
}

const fn category_slug(cat: labby_primitives::plugin::Category) -> &'static str {
    cat.as_str()
}

fn registered_service_kind(
    name: &'static str,
    category: labby_primitives::plugin::Category,
) -> RegisteredServiceKind {
    use labby_primitives::plugin::Category;

    if name == "beads" {
        return RegisteredServiceKind::BuiltInUpstreamApi;
    }

    if matches!(category, Category::Bootstrap) {
        return RegisteredServiceKind::BootstrapOperator;
    }

    match name {
        "doctor" | "setup" | "loggifly" => RegisteredServiceKind::BootstrapOperator,
        _ => RegisteredServiceKind::BuiltInUpstreamApi,
    }
}

#[cfg(test)]
mod tests;
