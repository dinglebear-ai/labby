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

use labby_codemode::EventPoll;
use labby_codemode::file_handles::RunArtifacts;
use labby_gateway::gateway::code_mode::native::{
    CodeModeNativeProvider, NativeInterception, StashHandover, nested_execution_refused,
    starts_nested_execution,
};
use labby_gateway::upstream::tool_error::mcp_error_data_kind;
use labby_runtime::error::ToolError;
use rmcp::RoleServer;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CompleteRequestParams, CompleteResult,
    ContentBlock, ReadResourceResult, ResourceTemplate, Tool,
};
use rmcp::service::RequestContext;
use tracing::Instrument as _;

use crate::mcp::permanent_tools::SkillLibraryDescriptorMode;
use crate::mcp::server::LabMcpServer;

struct NativeRequest {
    server: LabMcpServer,
    context: RequestContext<RoleServer>,
    /// The run's native descriptors, built on first use. Every call still
    /// passes the dispatch gates, so the list only decides what is offered.
    tools: tokio::sync::OnceCell<Vec<Tool>>,
    /// Pictures the run looked at. A script's result is text, so they go out
    /// beside it as pictures.
    pictures: std::sync::Mutex<Vec<ContentBlock>>,
}

/// How many pictures one run may look at. Each takes a large share of what a
/// model reads in one request.
const MAX_PICTURES_PER_RUN: usize = 4;

/// How much base64 those pictures hold together. HTTP clients such as the stdio
/// bridge take JSON bodies of at most 16 MiB, and the text of a result can be
/// 8 MiB of that, since a 4 MiB envelope goes out twice.
const MAX_PICTURE_BYTES_PER_RUN: usize = 7 * 1024 * 1024;

impl NativeRequest {
    /// The original request's context, marked as used from inside its run.
    fn inner_context(&self) -> RequestContext<RoleServer> {
        let mut context = self.context.clone();
        context.extensions.insert(NativeCodeModeDispatch);
        // A nested run's request still carries the mark of the call around it.
        context.extensions.remove::<PastInterceptors>();
        context
    }

    async fn tools(&self) -> &[Tool] {
        self.tools
            .get_or_init(|| self.server.code_mode_native_tool_descriptors(&self.context))
            .await
    }

    async fn offers(&self, service: &str) -> Result<(), ToolError> {
        if self.tools().await.iter().any(|tool| tool.name == service) {
            return Ok(());
        }
        Err(ToolError::Sdk {
            sdk_kind: "not_found".to_owned(),
            message: format!("Labby service `{service}` is not available here"),
        })
    }

    /// Keep the pictures in `result` for the end of the run.
    fn keep_pictures(&self, result: &mut CallToolResult) -> Result<(), ToolError> {
        let (pictures, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut result.content)
            .into_iter()
            .partition(|block| matches!(block, ContentBlock::Image(_)));
        result.content = rest;
        let mut kept = self
            .pictures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let bytes: usize = kept
            .iter()
            .chain(&pictures)
            .filter_map(ContentBlock::as_image)
            .map(|picture| picture.data.len())
            .sum();
        if kept.len() + pictures.len() > MAX_PICTURES_PER_RUN || bytes > MAX_PICTURE_BYTES_PER_RUN {
            return Err(ToolError::Sdk {
                sdk_kind: "quota_exceeded".to_owned(),
                message: format!(
                    "one Code Mode run can look at {MAX_PICTURES_PER_RUN} pictures of 7 MiB together as base64; look at the others in another run"
                ),
            });
        }
        kept.extend(pictures);
        Ok(())
    }
}

static REQUESTS: LazyLock<dashmap::DashMap<String, Arc<NativeRequest>>> =
    LazyLock::new(dashmap::DashMap::new);

/// Request-extension marker for a call that Code Mode dispatched to a native
/// router on the caller's behalf. Extensions never cross the wire, so only
/// this module can set it. It lets the call reach a router that Code Mode
/// keeps off `tools/list`; every other gate still applies.
#[derive(Debug, Clone, Copy)]
struct NativeCodeModeDispatch;

/// The call after its request interceptors, if any covers it. They ran before
/// the person was asked about the call, so none may change it again.
#[derive(Clone)]
pub(super) struct PastInterceptors(pub(super) Option<Arc<NativeInterception>>);

/// Whether `context` belongs to a native call dispatched from Code Mode.
pub(crate) fn is_native_code_mode_dispatch(context: &RequestContext<RoleServer>) -> bool {
    context.extensions.get::<NativeCodeModeDispatch>().is_some()
}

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

/// Keeps one request registered for the length of a Code Mode run.
pub(crate) struct NativeRequestGuard(String);

impl NativeRequestGuard {
    pub(crate) fn token(&self) -> &str {
        &self.0
    }
}

/// The pictures the run behind `token` looked at, each handed out once.
pub(crate) fn take_pictures(token: &str) -> Vec<ContentBlock> {
    request(token).map_or_else(
        |_| Vec::new(),
        |native| {
            std::mem::take(
                &mut *native
                    .pictures
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            )
        },
    )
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
            tools: tokio::sync::OnceCell::new(),
            pictures: std::sync::Mutex::default(),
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
                || !self.service_visible_on_mcp(service.name)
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

/// Keep the JSON-RPC error's class (invalid params, a policy denial, …) instead
/// of reporting an internal error.
fn native_error(error: &rmcp::ErrorData) -> ToolError {
    if let Some(refusal) = super::interceptors::native_refusal(error) {
        return refusal;
    }
    ToolError::Sdk {
        sdk_kind: mcp_error_data_kind(error).to_owned(),
        message: error.message.to_string(),
    }
}

/// Dispatch one call with the registered request's own authority. PAST is unset
/// for a call that has not met its interceptors yet.
fn dispatch(
    token: &str,
    mut call: CallToolRequestParams,
    scope_restricted: bool,
    artifacts: Option<RunArtifacts>,
    past: Option<PastInterceptors>,
) -> Pin<Box<dyn Future<Output = Result<CallToolResponse, ToolError>> + Send + '_>> {
    Box::pin(async move {
        let native = request(token)?;
        if scope_restricted && starts_nested_execution(&call) {
            return Err(nested_execution_refused(&call.name));
        }
        native.offers(&call.name).await?;
        // The script's own `_meta` is dropped: per-call fields such as a
        // progress token belong to the outer request. The caller's
        // protocol and capabilities are carried over so request-scoped
        // checks, like destructive confirmation, see the real client.
        call.meta = caller_meta(&native.context);
        let mut context = native.inner_context();
        if let Some(past) = past {
            context.extensions.insert(past);
        }
        if let Some(artifacts) = artifacts {
            context.extensions.insert(artifacts);
        }
        let mut response = native
            .server
            .boxed_call_tool_response_impl(call, context)
            .await
            .map_err(|error| native_error(&error))?;
        if let CallToolResponse::Complete(result) = &mut response {
            native.keep_pictures(result)?;
        }
        Ok(response)
    })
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
            Ok(native.tools().await.to_vec())
        })
    }

    fn call<'a>(
        &'a self,
        token: &'a str,
        call: CallToolRequestParams,
        scope_restricted: bool,
        artifacts: Option<RunArtifacts>,
        intercepted: Option<Arc<NativeInterception>>,
    ) -> Pin<Box<dyn Future<Output = Result<CallToolResponse, ToolError>> + Send + 'a>> {
        let past = Some(PastInterceptors(intercepted));
        dispatch(token, call, scope_restricted, artifacts, past)
    }

    fn read_resource<'a>(
        &'a self,
        token: &'a str,
        uri: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<ReadResourceResult, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let native = stash_request(token).await?;
            let response = native
                .server
                .read_file_stash_resource(uri, &native.context)
                .await
                .map_err(|error| native_error(&error))?;
            match response {
                rmcp::model::ReadResourceResponse::Complete(mut result) => {
                    super::labels::label_own_answer("stash", "", &mut result.meta);
                    Ok(result)
                }
                _ => Err(ToolError::internal_message(
                    "a Stash read answered with something other than the file",
                )),
            }
        })
    }

    fn stash_delete<'a>(
        &'a self,
        token: &'a str,
        params: serde_json::Value,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<(serde_json::Value, serde_json::Value), ToolError>>
                + Send
                + 'a,
        >,
    > {
        use crate::mcp::resource_operations as operations;
        Box::pin(async move {
            operations::require_enabled()?;
            let native = stash_request(token).await?;
            native
                .server
                .stash_delete_for_code_mode(params, &native.context)
                .await
                .map_err(|error| operations::code_mode_error(&error))
        })
    }

    fn resource_operation<'a>(
        &'a self,
        token: &'a str,
        operation: &'a str,
        params: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, ToolError>> + Send + 'a>> {
        use crate::mcp::resource_operations as operations;
        Box::pin(async move {
            operations::require_enabled()?;
            let method = operations::Method::of_code_mode(operation)
                .ok_or_else(|| ToolError::internal_message("unknown operation on a resource"))?;
            let stash = params
                .get("uri")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|uri| uri.starts_with("stash://"));
            let native = if stash {
                stash_request(token).await?
            } else {
                request(token)?
            };
            native
                .server
                .resource_operation(method, params, &native.context)
                .await
                .map_err(|error| operations::code_mode_error(&error))
        })
    }

    fn open_stash_file<'a>(
        &'a self,
        token: &'a str,
        file_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<StashHandover, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let native = stash_request(token).await?;
            native
                .server
                .open_file_stash_handover(file_id, &native.context)
                .await
        })
    }

    fn keep_artifact<'a>(
        &'a self,
        token: &'a str,
        keep: labby_codemode::ArtifactToKeep,
        artifacts: RunArtifacts,
    ) -> Pin<Box<dyn Future<Output = Result<Option<serde_json::Value>, ToolError>> + Send + 'a>>
    {
        Box::pin(async move {
            let asked = keep.choice != labby_codemode::StashChoice::Unsaid;
            let kept = async {
                let native = stash_request(token).await?;
                if let Some(id) = &keep.in_chat {
                    return native.server.chat_artifact(id, &native.context).await;
                }
                let place = native.server.artifact_place(&keep, &native.context);
                let Some(params) = place else {
                    return Ok(None);
                };
                let call = CallToolRequestParams::new("stash").with_arguments(
                    serde_json::Map::from_iter([
                        ("action".to_owned(), "stash.save_file".into()),
                        ("params".to_owned(), params),
                    ]),
                );
                let chosen = matches!(
                    &keep.choice,
                    labby_codemode::StashChoice::Yes {
                        folder: Some(_),
                        ..
                    }
                );
                let artifacts = if chosen {
                    artifacts
                } else {
                    artifacts.unasked()
                };
                let answer = dispatch(token, call, false, Some(artifacts), None).await?;
                crate::mcp::file_stash::kept_answer(answer).map(Some)
            };
            match kept.await {
                // This caller has no Stash, or may not save in it.
                Err(error) if !asked && matches!(error.kind(), "not_found" | "forbidden") => {
                    Ok(None)
                }
                kept => kept,
            }
        })
    }

    fn resource_templates<'a>(
        &'a self,
        token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ResourceTemplate>, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(match stash_request(token).await {
                Ok(_) => vec![crate::mcp::file_stash::template()],
                Err(error) if error.kind() == "not_found" => Vec::new(),
                Err(error) => return Err(error),
            })
        })
    }

    fn complete<'a>(
        &'a self,
        token: &'a str,
        request: CompleteRequestParams,
    ) -> Pin<Box<dyn Future<Output = Result<CompleteResult, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let native = stash_request(token).await?;
            native
                .server
                .complete_impl(request, native.inner_context())
                .await
                .map_err(|error| native_error(&error))
        })
    }

    fn list_events<'a>(
        &'a self,
        token: &'a str,
        upstream: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<serde_json::Value>, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let native = request(token)?;
            native
                .server
                .script_events(upstream, &native.inner_context())
                .await
        })
    }

    fn poll_events<'a>(
        &'a self,
        token: &'a str,
        poll: EventPoll,
    ) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let native = request(token)?;
            let attribution = labby_runtime::usage_actor::attribution()
                .unwrap_or_else(|| native.server.request_usage_attribution(&native.context));
            // A task of its own: opening an upstream stream from as deep as a
            // script's call would overflow a worker's stack in debug builds.
            let wait = async move {
                let context = native.inner_context();
                native.server.script_poll(poll, &context).await
            };
            let wait = labby_runtime::usage_actor::scope_attributed(attribution, wait);
            tokio_util::task::AbortOnDropHandle::new(tokio::spawn(wait.in_current_span()))
                .await
                .map_err(|error| ToolError::internal_message(error.to_string()))?
        })
    }
}

/// The registered request, where it may read Stash files at all: the `stash`
/// service is offered to it and its route shows Stash resources. A resource
/// read and a file handover both start here.
async fn stash_request(token: &str) -> Result<Arc<NativeRequest>, ToolError> {
    let native = request(token)?;
    native.offers("stash").await?;
    if !native.server.file_stash_resources_visible(&native.context) {
        return Err(ToolError::Sdk {
            sdk_kind: "not_found".to_owned(),
            message: "Stash resources are not available here".to_owned(),
        });
    }
    Ok(native)
}

#[cfg(test)]
#[path = "codemode_native"]
mod tests {
    mod regressions;

    use std::sync::Arc;

    use rmcp::RoleServer;
    use rmcp::service::RequestContext;

    use crate::mcp::route_scope::McpRouteScope;
    use crate::mcp::server::LabMcpServer;

    async fn server(route_scope: McpRouteScope, upstreams: &[&str]) -> LabMcpServer {
        let runtime = crate::dispatch::gateway::manager::GatewayRuntimeHandle::default();
        let manager = Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                std::path::PathBuf::from("config.toml"),
                runtime,
            ),
        );
        let mut config = crate::config::LabConfig::default();
        config.code_mode.enabled = true;
        config.upstream = upstreams
            .iter()
            .map(|name| {
                serde_json::from_value(serde_json::json!({
                    "name": name, "url": "http://127.0.0.1:9/mcp",
                }))
                .unwrap()
            })
            .collect();
        manager
            .seed_config_unchecked_for_tests(config.to_gateway_config())
            .await;
        LabMcpServer {
            installation_id: None,
            registry: Arc::new(crate::registry::build_default_registry()),
            access_runtime: Arc::new(crate::access::AccessRuntime::blocked_unavailable()),
            file_stash_runtime: Arc::new(crate::file_stash::FileStashRuntime::blocked()),
            code_mode_app_state: manager.code_mode_app_state(),
            gateway_manager: Some(manager),
            peers: Default::default(),
            last_listed_tool_contract: Default::default(),
            route_runtime: Default::default(),
            client_registry: Default::default(),
            transport_label: "test",
            route_scope,
            relay_session_id: 0,
            noted_caller: Default::default(),
            code_mode_widget_callbacks_enabled_for_test: false,
        }
    }

    fn admin_context(
        peer: rmcp::service::Peer<RoleServer>,
        project_unavailable: bool,
    ) -> RequestContext<RoleServer> {
        let mut context = RequestContext::new(rmcp::model::NumberOrString::Number(1), peer);
        let mut parts = axum::http::Request::new(()).into_parts().0;
        parts
            .extensions
            .insert(labby_auth::auth_context::AuthContext {
                sub: "admin".to_owned(),
                actor_key: None,
                scopes: vec!["lab:admin".to_owned()],
                issuer: "https://lab.example.com".to_owned(),
                via_session: true,
                csrf_token: None,
                email: None,
            });
        if project_unavailable {
            parts
                .extensions
                .insert(crate::mcp::bound_access::ProjectAccessObservation::Unavailable);
        }
        context.extensions.insert(parts);
        context
    }

    /// Every member of a Team route has the same subject, so the run must say so,
    /// or members would own, and read, each other's artifacts.
    #[tokio::test]
    async fn only_a_team_route_marks_its_code_mode_subject_as_shared() {
        let mut team = McpRouteScope::protected_subset("team", ["alpha"], ["gateway"], true);
        let McpRouteScope::ProtectedSubset { team_id, .. } = &mut team else {
            unreachable!("a protected subset");
        };
        *team_id = Some("alpha".to_owned());
        for (scope, shared) in [(team, true), (McpRouteScope::Root, false)] {
            let (transport, _client) = tokio::io::duplex(256 * 1024);
            let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
                server(scope, &[]).await,
                transport,
                None,
            );
            let context = admin_context(running.peer().clone(), false);
            let (caller, _, _guards) = running
                .service()
                .mcp_code_mode_caller(&context, false, labby_codemode::ToolScope::default())
                .await;
            let host = caller.host_context().expect("an authenticated caller");
            assert_eq!(host.shared_subject, shared);
            let subject = if shared { "team:alpha" } else { "admin" };
            assert_eq!(caller.subject(), Some(subject));
        }
    }

    /// The namespace is offered only on an unnarrowed, non-Project route of a
    /// gateway that owns the `labby` name; anywhere else the routers stay on
    /// `tools/list`, so a caller never loses one it cannot reach through
    /// Code Mode.
    #[tokio::test]
    async fn native_routers_stay_listed_where_the_namespace_is_unreachable() {
        let cases = [
            ("root", McpRouteScope::Root, &[][..], false, true),
            (
                "upstream allowlist",
                McpRouteScope::protected_subset("team", ["alpha"], ["gateway"], true),
                &[][..],
                false,
                false,
            ),
            ("project binding", McpRouteScope::Root, &[][..], true, false),
            (
                "shadowing upstream",
                McpRouteScope::Root,
                &["labby"][..],
                false,
                false,
            ),
        ];
        for (label, scope, upstreams, project, reachable) in cases {
            let server = server(scope, upstreams).await;
            let (transport, _client) = tokio::io::duplex(256 * 1024);
            let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
                server, transport, None,
            );
            let context = admin_context(running.peer().clone(), project);
            let native = running
                .service()
                .code_mode_native_tool_descriptors(&context)
                .await;
            let listed: Vec<_> = running
                .service()
                .list_tools_impl(None, context)
                .await
                .unwrap()
                .tools
                .into_iter()
                .map(|tool| tool.name.to_string())
                .collect();
            assert_eq!(!native.is_empty(), reachable, "{label}: {native:?}");
            // A Project observation without a usable binding lists nothing
            // at all, so only the other cases still list the routers.
            if !reachable && !project {
                assert!(
                    listed.iter().any(|name| name == "gateway"),
                    "{label}: gateway stays listed: {listed:?}"
                );
            }
        }
    }
}
