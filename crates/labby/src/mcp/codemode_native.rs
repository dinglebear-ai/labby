//! Labby's own MCP services, served to Code Mode under the `labby` namespace.
//!
//! A Code Mode run registers its *original* request here for as long as the
//! run lasts and hands the gateway an opaque token (see
//! `labby_gateway::gateway::code_mode::native`). Discovery lists the native
//! router tools that request could call directly, and every call goes through
//! [`LabMcpServer::boxed_call_tool_response_impl`] with a clone of that same
//! request context. Route, loadout, scope, admin, Stash identity, and
//! destructive-confirmation gates therefore run exactly as they do for a direct
//! `tools/call`: Code Mode reaches these services, it never widens them.
//!
//! This replaces dispatch through the synthetic `__in_process__<service>`
//! peers, which cannot carry a caller's verified identity or access lease and
//! are therefore discovery-only.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};

use labby_gateway::gateway::code_mode::native::CodeModeNativeProvider;
use labby_runtime::error::ToolError;
use rmcp::RoleServer;
use rmcp::model::{CallToolRequestParams, CallToolResponse, Tool};
use rmcp::service::RequestContext;

use crate::mcp::permanent_tools::SkillLibraryDescriptorMode;
use crate::mcp::server::LabMcpServer;

struct NativeRequest {
    server: LabMcpServer,
    context: RequestContext<RoleServer>,
}

static REQUESTS: LazyLock<dashmap::DashMap<String, Arc<NativeRequest>>> =
    LazyLock::new(dashmap::DashMap::new);

/// Request-extension marker for a call that Code Mode dispatched to a native
/// router on the caller's behalf. Extensions never cross the wire, so only
/// this module can set it. It lets the call reach a router that Code Mode
/// keeps off `tools/list`; every other gate still applies.
#[derive(Debug, Clone, Copy)]
struct NativeCodeModeDispatch;

/// Whether `context` belongs to a native call dispatched from Code Mode.
pub(crate) fn is_native_code_mode_dispatch(context: &RequestContext<RoleServer>) -> bool {
    context.extensions.get::<NativeCodeModeDispatch>().is_some()
}

/// Keeps one request registered for the length of a Code Mode run.
/// The inner call's `_meta`: the outer caller's protocol version, client
/// identity and capabilities, and nothing else from either request.
fn caller_meta(context: &RequestContext<RoleServer>) -> Option<rmcp::model::RequestMetaObject> {
    let mut meta = rmcp::model::RequestMetaObject::new();
    if let Some(version) = context.meta.protocol_version() {
        meta.set_protocol_version(version);
    }
    if let Some(info) = context.meta.client_info() {
        meta.set_client_info(info);
    }
    if let Some(capabilities) = context.meta.client_capabilities() {
        meta.set_client_capabilities(capabilities);
    }
    crate::mcp::legacy_input::advertise_declared_capabilities(&mut meta, context);
    (!meta.0.0.is_empty()).then_some(meta)
}

pub(crate) struct NativeRequestGuard(String);

impl NativeRequestGuard {
    pub(crate) fn token(&self) -> &str {
        &self.0
    }
}

impl Drop for NativeRequestGuard {
    fn drop(&mut self) {
        REQUESTS.remove(&self.0);
    }
}

/// Register `context` so the run's Code Mode can reach Labby's own services
/// with it. Callers register only when
/// [`crate::mcp::peer_contract::PeerContract::code_mode_native_reachable`]
/// holds, the same predicate that takes the routers off `tools/list`.
pub(crate) fn register_native_request(
    server: &LabMcpServer,
    context: &RequestContext<RoleServer>,
) -> NativeRequestGuard {
    let token = format!("nativectx_{}", ulid::Ulid::new());
    REQUESTS.insert(
        token.clone(),
        Arc::new(NativeRequest {
            server: server.clone(),
            context: context.clone(),
        }),
    );
    NativeRequestGuard(token)
}

fn expired() -> ToolError {
    ToolError::Forbidden {
        message: "Labby's own services are not available to this Code Mode run".to_owned(),
        required_scopes: vec!["lab".to_owned()],
    }
}

fn request(token: &str) -> Result<Arc<NativeRequest>, ToolError> {
    REQUESTS
        .get(token)
        .map(|entry| Arc::clone(entry.value()))
        .ok_or_else(expired)
}

impl LabMcpServer {
    /// Native router descriptors this request may call, for the Code Mode
    /// catalog. Uses the same per-service visibility as `tools/list` in raw
    /// mode, with Stash only for a caller-bound native transport and without
    /// MCP App metadata, which a Code Mode result cannot render.
    pub(crate) async fn code_mode_native_tool_descriptors(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Vec<Tool> {
        let peer_contract = self.peer_contract_for_request(context);
        if !peer_contract.code_mode_native_reachable().await {
            return Vec::new();
        }
        let mode = SkillLibraryDescriptorMode::Hidden;
        let mut tools = Vec::new();
        for service in self.registry.services() {
            if !self.registry.supports_mcp_dispatch(service.name)
                || !mode.exposes_service(service.name)
                || (service.name == "stash" && !peer_contract.audience.native_stash_caller)
                || !self.service_visible_on_mcp(service.name).await
            {
                continue;
            }
            tools.push(
                self.registry
                    .permanent_tools()
                    .builtin_service_tool(service, false, mode),
            );
        }
        tools
    }
}

/// Native actions that start a nested Code Mode execution. Such an execution
/// rebuilds its scope from the route, so a narrowed run must not reach it.
fn starts_nested_execution(call: &CallToolRequestParams) -> bool {
    let action = call
        .arguments
        .as_ref()
        .and_then(|arguments| arguments.get("action"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    call.name == "snippets"
        && matches!(
            action,
            "snippets.exec" | "snippets.test" | "snippets.replay" | "snippets.preview"
        )
}

/// The product adapter wired into the gateway manager at startup.
pub(crate) struct CanonicalNativeProvider;

impl CodeModeNativeProvider for CanonicalNativeProvider {
    fn tools<'a>(
        &'a self,
        token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Tool>, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let native = request(token)?;
            Ok(native
                .server
                .code_mode_native_tool_descriptors(&native.context)
                .await)
        })
    }

    fn call<'a>(
        &'a self,
        token: &'a str,
        mut call: CallToolRequestParams,
        scope_restricted: bool,
    ) -> Pin<Box<dyn Future<Output = Result<CallToolResponse, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let native = request(token)?;
            if scope_restricted && starts_nested_execution(&call) {
                return Err(ToolError::Forbidden {
                    message: format!(
                        "`labby::{}` cannot start a nested Code Mode execution from a run narrowed by `upstreams`, `tools`, read-only mode, or a snippet's declared tools; call it from an unrestricted `codemode` run or call the router directly",
                        call.name
                    ),
                    required_scopes: Vec::new(),
                });
            }
            if !native
                .server
                .code_mode_native_tool_descriptors(&native.context)
                .await
                .iter()
                .any(|tool| tool.name == call.name)
            {
                return Err(ToolError::Sdk {
                    sdk_kind: "not_found".to_owned(),
                    message: format!("Labby service `{}` is not available here", call.name),
                });
            }
            // The script's own `_meta` is dropped: per-call fields such as a
            // progress token belong to the outer request. The caller's
            // protocol and capabilities are carried over so request-scoped
            // checks, like destructive confirmation, see the real client.
            call.meta = caller_meta(&native.context);
            let mut context = native.context.clone();
            context.extensions.insert(NativeCodeModeDispatch);
            native
                .server
                .boxed_call_tool_response_impl(call, context)
                .await
                .map_err(|error| ToolError::Sdk {
                    sdk_kind: "internal_error".to_owned(),
                    message: error.message.to_string(),
                })
        })
    }
}
