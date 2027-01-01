//! Labby's own MCP services, reached from Code Mode under the `labby` namespace.
//!
//! The synthetic `__in_process__<service>` peers cannot carry a caller's
//! verified identity, access lease, or route, so Code Mode never dispatches a
//! native action through them (see `search::filter_in_process_for_access`).
//! This module is the replacement: the product host registers the *original*
//! request for the length of one Code Mode run and hands the gateway an opaque
//! token for it (on [`ToolScope::request_native_context`]). Discovery lists the
//! router tools that request could call directly, and each call is dispatched
//! by the host through the same `tools/call` path as a direct call, so every
//! route, loadout, scope, admin, and Stash identity gate is evaluated exactly
//! once and exactly as before. Nothing here grants authority.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use labby_codemode::file_handles::RunArtifacts;
use labby_codemode::labels::RunLabels;
use labby_codemode::{ArtifactToKeep, CodeModeSurface, EventPoll, StashChoice, ToolScope};
use labby_runtime::error::ToolError;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CompleteRequestParams, CompleteResult,
    ReadResourceResult, ResourceTemplate, Tool,
};
use serde_json::Value;

use crate::interceptors::InterceptedCall;
use crate::upstream::types::UpstreamTool;

/// Code Mode namespace for Labby's own services (`labby::gateway`, ...).
pub const NATIVE_NAMESPACE: &str = "labby";

/// A File Stash file opened for one tool call: what the host needs to hand it
/// to an upstream tool. The bytes sit in a private temporary file that is
/// removed when this value is dropped, so nothing outlives the call.
#[derive(Debug)]
pub struct StashHandover {
    /// The file's display name in the Stash, for `FileInput.name`.
    pub name: String,
    pub content_type: String,
    pub size: u64,
    /// SHA-256 of the bytes, base64url without padding, as the files
    /// extension spells digests. Computed while the bytes were copied.
    pub sha256: String,
    /// Where the copy is. Never shown to the run.
    pub spool: tempfile::TempPath,
}

/// A script's call after its request interceptors. The host puts the answer
/// through the response side.
pub struct NativeInterception {
    call: InterceptedCall,
    labels: RunLabels,
    id: String,
}

impl NativeInterception {
    pub(super) fn new(call: InterceptedCall, labels: RunLabels, id: String) -> Self {
        Self { call, labels, id }
    }

    #[must_use]
    pub fn call(&self) -> &InterceptedCall {
        &self.call
    }

    /// Note the labels on ANSWER for the run. Call it before an interceptor can
    /// change or withhold the answer, or add labels in Labby's name.
    pub fn note_answer(&self, answer: &CallToolResult) {
        super::labels::note_own_answer(&self.labels, &self.id, answer);
    }
}

/// Whether CALL starts a nested Code Mode execution. Such an execution rebuilds
/// its scope from the route, so a narrowed run must not reach it.
#[must_use]
pub fn starts_nested_execution(call: &CallToolRequestParams) -> bool {
    let action = call
        .arguments
        .as_ref()
        .and_then(|arguments| arguments.get("action"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    call.name == "snippets" && crate::labels::snippet_action_runs_code(action)
}

/// What a narrowed run is told when it calls such an action of SERVICE.
#[must_use]
pub fn nested_execution_refused(service: &str) -> ToolError {
    ToolError::Forbidden {
        message: format!(
            "`labby::{service}` cannot start a nested Code Mode execution from a run narrowed by `upstreams`, `tools`, read-only mode, or a snippet's declared tools; call it from an unrestricted `codemode` run or call the router directly"
        ),
        required_scopes: Vec::new(),
    }
}

/// Host adapter that lists and dispatches Labby's own MCP services for one
/// registered request. The gateway never interprets or persists the token.
pub trait CodeModeNativeProvider: Send + Sync {
    /// The native router descriptors the registered request may call directly,
    /// with their advertised annotations. An unknown or expired token yields an
    /// error, never a wider list.
    fn tools<'a>(
        &'a self,
        token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Tool>, ToolError>> + Send + 'a>>;

    /// Dispatch one native router call with the registered request's own
    /// authority. `input_required` results (destructive-action confirmation)
    /// are returned unchanged for the caller to answer. `scope_restricted`
    /// says the calling run is narrowed (namespaces, tools, read-only, or a
    /// snippet's declared tools): the host must then refuse any native action
    /// that starts a nested Code Mode execution, because that execution would
    /// rebuild its scope from the route and escape the narrowing. `artifacts`
    /// opens the artifacts of the calling run, for an action that takes one.
    /// `intercepted` is the call after its request interceptors, which ran
    /// before the caller was asked about it: the host runs none of them again,
    /// and puts the answer through the response side.
    fn call<'a>(
        &'a self,
        token: &'a str,
        request: CallToolRequestParams,
        scope_restricted: bool,
        artifacts: Option<RunArtifacts>,
        intercepted: Option<Arc<NativeInterception>>,
    ) -> Pin<Box<dyn Future<Output = Result<CallToolResponse, ToolError>> + Send + 'a>>;

    /// Read a resource that one of Labby's own services serves, with the
    /// registered request's own authority. A host that serves none keeps this answer.
    fn read_resource<'a>(
        &'a self,
        token: &'a str,
        uri: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<ReadResourceResult, ToolError>> + Send + 'a>> {
        let _ = (token, uri);
        Box::pin(std::future::ready(Err(ToolError::Sdk {
            sdk_kind: "not_found".to_owned(),
            message: "Labby's own services serve no resources here".to_owned(),
        })))
    }

    /// Find the Stash file that `params` asks to delete. Answers the arguments
    /// of the `stash` call that deletes it, for the host to make, and the
    /// script's result once that call has worked.
    fn stash_delete<'a>(
        &'a self,
        token: &'a str,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = Result<(Value, Value), ToolError>> + Send + 'a>> {
        let _ = token;
        drop(params);
        Box::pin(std::future::ready(Err(ToolError::Sdk {
            sdk_kind: "not_found".to_owned(),
            message: "operations on resources are not available here".to_owned(),
        })))
    }

    /// Look up, list, search, write or delete a resource of Labby's own or of
    /// a connected server, with the registered request's own authority.
    /// `operation` is the name of the Code Mode call. A host without these
    /// operations keeps this answer.
    fn resource_operation<'a>(
        &'a self,
        token: &'a str,
        operation: &'a str,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>> {
        let _ = (token, operation);
        drop(params);
        Box::pin(std::future::ready(Err(ToolError::Sdk {
            sdk_kind: "not_found".to_owned(),
            message: "operations on resources are not available here".to_owned(),
        })))
    }

    /// Open a File Stash file the registered request may read, for handing
    /// to an upstream tool. It passes the same checks as reading
    /// `stash://me/files/<id>` with [`Self::read_resource`]. A host without a
    /// Stash keeps this answer.
    fn open_stash_file<'a>(
        &'a self,
        token: &'a str,
        file_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<StashHandover, ToolError>> + Send + 'a>> {
        let _ = (token, file_id);
        Box::pin(std::future::ready(Err(ToolError::Sdk {
            sdk_kind: "not_found".to_owned(),
            message: "Labby's File Stash is not available here".to_owned(),
        })))
    }

    /// Keep a copy of an artifact of the calling run in the registered
    /// request's File Stash, as a call to `stash.save_file` would, and answer
    /// with where it is. `None` means that there is no place for it, which only
    /// a script that did not ask may be told. A host without a Stash keeps this
    /// answer.
    fn keep_artifact<'a>(
        &'a self,
        token: &'a str,
        keep: ArtifactToKeep,
        artifacts: RunArtifacts,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Value>, ToolError>> + Send + 'a>> {
        let _ = token;
        drop(artifacts);
        Box::pin(std::future::ready(if keep.choice == StashChoice::Unsaid {
            Ok(None)
        } else {
            Err(ToolError::Sdk {
                sdk_kind: "not_found".to_owned(),
                message: "Labby's File Stash is not available here".to_owned(),
            })
        }))
    }

    /// The resource templates of Labby's own services that the registered
    /// request may read a resource of. A host that serves none keeps this answer.
    fn resource_templates<'a>(
        &'a self,
        token: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<ResourceTemplate>, ToolError>> + Send + 'a>> {
        let _ = token;
        Box::pin(std::future::ready(Ok(Vec::new())))
    }

    /// Suggest values for one of [`Self::resource_templates`], with the
    /// registered request's own authority.
    fn complete<'a>(
        &'a self,
        token: &'a str,
        request: CompleteRequestParams,
    ) -> Pin<Box<dyn Future<Output = Result<CompleteResult, ToolError>> + Send + 'a>> {
        drop((token, request));
        Box::pin(std::future::ready(Err(ToolError::Sdk {
            sdk_kind: "not_found".to_owned(),
            message: "Labby's own services suggest no values here".to_owned(),
        })))
    }

    /// The MCP Events the registered request could list directly: those of the
    /// connected UPSTREAM, whose failure is an error, or everything there is.
    fn list_events<'a>(
        &'a self,
        token: &'a str,
        upstream: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Value>, ToolError>> + Send + 'a>> {
        let _ = (token, upstream);
        Box::pin(std::future::ready(Err(no_events())))
    }

    /// Read one event's occurrences as the registered request could, waiting
    /// until `poll.wait_until` for a first one.
    fn poll_events<'a>(
        &'a self,
        token: &'a str,
        poll: EventPoll,
    ) -> Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>> {
        drop((token, poll));
        Box::pin(std::future::ready(Err(no_events())))
    }
}

fn no_events() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "not_found".to_owned(),
        message: "MCP Events are not available here".to_owned(),
    }
}

/// Whether `name` names the native namespace under Code Mode's usual
/// namespace matching, which ignores case (`Labby`, `LABBY`).
#[must_use]
pub fn is_native_namespace(name: &str) -> bool {
    matches!(
        labby_codemode::resolve_namespace_alias(name, [NATIVE_NAMESPACE]),
        labby_codemode::NamespaceResolution::Resolved(_)
    )
}

/// Whether a configured upstream name would resolve to the native namespace.
/// Such an upstream keeps the namespace, and the native services stay off the
/// Code Mode catalog, so an existing configuration never changes meaning.
#[must_use]
pub fn shadows_native_namespace(upstream: &str) -> bool {
    is_native_namespace(upstream)
}

impl crate::gateway::manager::GatewayManager {
    /// Whether this manager serves the native namespace at all: a host adapter
    /// is wired and no configured upstream already owns the `labby` name. The
    /// MCP surface hides the native routers only when this holds.
    pub async fn code_mode_native_namespace_available(&self) -> bool {
        if self.code_mode_native_provider.is_none() {
            return false;
        }
        let shadowed = self
            .config
            .read()
            .await
            .upstream
            .iter()
            .any(|upstream| shadows_native_namespace(&upstream.name));
        if shadowed {
            tracing::warn!(
                surface = "dispatch",
                service = "code_mode",
                action = "native.namespace",
                kind = "namespace_shadowed",
                "a configured upstream owns the `labby` Code Mode namespace; Labby's own services are not offered in Code Mode"
            );
        }
        !shadowed
    }

    /// The request token that serves the native namespace to this run, when
    /// the run may use it: an MCP run whose surface bound a native context,
    /// with a host adapter wired, and no configured upstream that already owns
    /// the `labby` namespace.
    pub(crate) async fn code_mode_native_token<'a>(
        &self,
        scope: &'a ToolScope,
        surface: CodeModeSurface,
    ) -> Option<(&'a str, Arc<dyn CodeModeNativeProvider>)> {
        if surface != CodeModeSurface::Mcp {
            return None;
        }
        let token = scope.request_native_context()?;
        let provider = Arc::clone(self.code_mode_native_provider.as_ref()?);
        self.code_mode_native_namespace_available()
            .await
            .then_some((token, provider))
    }

    /// Labby's own router tools for this run's discovery catalog, under the
    /// native namespace. Empty when the run cannot use the namespace or the
    /// host could not list them; never wider than the request's direct list.
    pub(crate) async fn code_mode_native_tools(
        &self,
        scope: &ToolScope,
        surface: CodeModeSurface,
    ) -> Vec<UpstreamTool> {
        let Some((token, provider)) = self.code_mode_native_token(scope, surface).await else {
            return Vec::new();
        };
        let namespace: Arc<str> = Arc::from(NATIVE_NAMESPACE);
        match provider.tools(token).await {
            Ok(tools) => tools
                .into_iter()
                .map(|tool| crate::upstream::pool::cached_upstream_tool(tool, &namespace).1)
                .collect(),
            Err(error) => {
                tracing::warn!(
                    surface = "dispatch",
                    service = "code_mode",
                    action = "native.catalog",
                    kind = error.kind(),
                    "Labby's own services are unavailable to this Code Mode run"
                );
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)] // fixtures construct rmcp Tool values directly
#[path = "native"]
mod tests {
    mod stash;

    use super::*;
    use crate::gateway::manager::GatewayManager;
    use crate::gateway::runtime::GatewayRuntimeHandle;
    use labby_codemode::{CodeModeCaller, CodeModeHost, ExecCtx};
    use rmcp::model::{InputRequiredResult, ToolAnnotations};
    use serde_json::json;
    use std::sync::Mutex;

    #[test]
    fn only_names_that_normalize_to_labby_shadow_the_namespace() {
        for name in ["labby", "Labby", "LABBY", " labby "] {
            assert!(shadows_native_namespace(name), "{name}");
        }
        for name in ["claude-labby", "lab-by", "labby2", "lab", ""] {
            assert!(!shadows_native_namespace(name), "{name}");
        }
    }

    const TOKEN: &str = "nativectx_test";

    fn router(name: &'static str, read_only: bool) -> Tool {
        let schema = json!({
            "type": "object",
            "properties": {"action": {"type": "string"}, "params": {"type": "object"}},
            "required": ["action"]
        });
        Tool::new(
            name,
            "fixture native router",
            Arc::new(schema.as_object().unwrap().clone()),
        )
        .annotate(
            ToolAnnotations::new()
                .read_only(read_only)
                .destructive(false),
        )
    }

    /// Records every dispatched request and answers from a script.
    struct StubProvider {
        calls: Mutex<Vec<CallToolRequestParams>>,
        ask_first: bool,
    }

    impl CodeModeNativeProvider for StubProvider {
        fn tools<'a>(
            &'a self,
            token: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<Tool>, ToolError>> + Send + 'a>> {
            Box::pin(async move {
                if token != TOKEN {
                    return Err(ToolError::Forbidden {
                        message: "expired".into(),
                        required_scopes: vec!["lab".into()],
                    });
                }
                Ok(vec![router("gateway", false), router("doctor", true)])
            })
        }

        fn call<'a>(
            &'a self,
            token: &'a str,
            request: CallToolRequestParams,
            _scope_restricted: bool,
            _artifacts: Option<RunArtifacts>,
            _intercepted: Option<Arc<NativeInterception>>,
        ) -> Pin<Box<dyn Future<Output = Result<CallToolResponse, ToolError>> + Send + 'a>>
        {
            Box::pin(async move {
                assert_eq!(token, TOKEN);
                self.calls.lock().unwrap().push(request.clone());
                if self.ask_first && request.request_state.is_none() {
                    return Ok(CallToolResponse::InputRequired(
                        InputRequiredResult::from_request_state("pending"),
                    ));
                }
                Ok(CallToolResponse::Complete(CallToolResult::structured(
                    json!({"ok": true, "service": request.name}),
                )))
            })
        }
    }

    fn manager(ask_first: bool) -> (tempfile::TempDir, GatewayManager, Arc<StubProvider>) {
        let dir = tempfile::tempdir().unwrap();
        let provider = Arc::new(StubProvider {
            calls: Mutex::new(Vec::new()),
            ask_first,
        });
        let dyn_provider: Arc<dyn CodeModeNativeProvider> = provider.clone();
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        )
        .with_code_mode_native_provider(dyn_provider);
        (dir, manager, provider)
    }

    fn bound_scope() -> ToolScope {
        ToolScope::default().with_request_native_context(Some(TOKEN))
    }

    #[tokio::test]
    async fn catalog_lists_native_routers_only_for_a_bound_mcp_run() {
        let (_dir, manager, _) = manager(false);
        let tools = manager
            .code_mode_native_tools(&bound_scope(), CodeModeSurface::Mcp)
            .await;
        let names = tools
            .iter()
            .map(|tool| (tool.upstream_name.as_ref(), tool.tool.name.as_ref()))
            .collect::<Vec<_>>();
        assert_eq!(names, [("labby", "gateway"), ("labby", "doctor")]);

        for (scope, surface) in [
            (ToolScope::default(), CodeModeSurface::Mcp),
            (bound_scope(), CodeModeSurface::Cli),
            (
                ToolScope::default().with_request_native_context(Some("other")),
                CodeModeSurface::Mcp,
            ),
        ] {
            assert!(
                manager
                    .code_mode_native_tools(&scope, surface)
                    .await
                    .is_empty(),
                "{scope:?} {surface:?}"
            );
        }
    }

    #[tokio::test]
    async fn native_call_dispatches_through_the_host_with_the_bound_request() {
        let (_dir, manager, provider) = manager(false);
        let outcome = CodeModeHost::call_tool(
            &manager,
            "Labby::gateway",
            json!({"action": "help"}),
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &bound_scope(),
            ExecCtx::none(),
        )
        .await
        .unwrap();
        assert_eq!(outcome.value["service"], "gateway");
        let calls = provider.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "gateway");
        assert_eq!(calls[0].arguments.as_ref().unwrap()["action"], "help");
    }

    #[tokio::test]
    async fn native_call_keeps_code_mode_run_policy() {
        let (_dir, manager, provider) = manager(false);
        let call = |id: &'static str, scope: ToolScope| {
            let manager = &manager;
            async move {
                CodeModeHost::call_tool(
                    manager,
                    id,
                    json!({"action": "help"}),
                    &CodeModeCaller::TrustedLocal,
                    CodeModeSurface::Mcp,
                    &scope,
                    ExecCtx::none(),
                )
                .await
            }
        };
        // A read-only run reaches only explicitly read-only routers.
        let error = call("labby::gateway", bound_scope().read_only())
            .await
            .unwrap_err();
        assert_eq!(error.kind, "forbidden");
        assert!(
            call("labby::doctor", bound_scope().read_only())
                .await
                .is_ok()
        );
        // An unlisted router is not found, and a namespace allowlist applies.
        let error = call("labby::stash", bound_scope()).await.unwrap_err();
        assert_eq!(error.kind, "not_found");
        let narrowed = ToolScope::scoped_namespaces(vec!["github".into()], Vec::new())
            .with_request_native_context(Some(TOKEN));
        let error = call("labby::gateway", narrowed).await.unwrap_err();
        assert_eq!(error.kind, "not_found");
        // Without a bound request the namespace is an ordinary upstream name.
        assert!(call("labby::gateway", ToolScope::default()).await.is_err());
        assert_eq!(
            provider.calls.lock().unwrap().len(),
            1,
            "only labby::doctor ran"
        );
    }

    #[tokio::test]
    async fn native_errors_keep_labbys_own_error_contract() {
        struct Failing;
        impl CodeModeNativeProvider for Failing {
            fn tools<'a>(
                &'a self,
                _: &'a str,
            ) -> Pin<Box<dyn Future<Output = Result<Vec<Tool>, ToolError>> + Send + 'a>>
            {
                Box::pin(async { Ok(vec![router("snippets", false)]) })
            }
            fn call<'a>(
                &'a self,
                _: &'a str,
                _: CallToolRequestParams,
                _: bool,
                _: Option<RunArtifacts>,
                _: Option<Arc<NativeInterception>>,
            ) -> Pin<Box<dyn Future<Output = Result<CallToolResponse, ToolError>> + Send + 'a>>
            {
                Box::pin(async {
                    Ok(CallToolResponse::Complete(
                        CallToolResult::structured_error(json!({
                            "ok": false,
                            "service": "snippets",
                            "action": "snippets.replay",
                            "error": {
                                "contract_version": 1,
                                "kind": "confirmation_required",
                                "message": "replay needs confirmation",
                                "origin": "policy",
                                "side_effects": "none_expected",
                                "recovery": {
                                    "action": "confirm",
                                    "same_arguments": "never",
                                    "guidance": "Confirm, then retry."
                                }
                            }
                        })),
                    ))
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        )
        .with_code_mode_native_provider(Arc::new(Failing));
        let error = CodeModeHost::call_tool(
            &manager,
            "labby::snippets",
            json!({"action": "snippets.replay"}),
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &bound_scope(),
            ExecCtx::none(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind, "confirmation_required");
        assert_eq!(error.tool.as_deref(), Some("labby::snippets"));
    }

    #[tokio::test]
    async fn a_configured_labby_upstream_keeps_the_namespace() {
        let (dir, _, _) = manager(false);
        std::fs::write(
            dir.path().join("config.toml"),
            "[[upstream]]\nname = \"Labby\"\nurl = \"http://127.0.0.1:9/mcp\"\n",
        )
        .unwrap();
        let provider: Arc<dyn CodeModeNativeProvider> = Arc::new(StubProvider {
            calls: Mutex::new(Vec::new()),
            ask_first: false,
        });
        let manager = GatewayManager::new(
            dir.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        )
        .with_code_mode_native_provider(provider);
        manager.reload_with_origin(None, None).await.unwrap();
        assert!(!manager.code_mode_native_namespace_available().await);
        assert!(
            manager
                .code_mode_native_tools(&bound_scope(), CodeModeSurface::Mcp)
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn native_confirmation_needs_the_run_input_broker() {
        let (_dir, manager, provider) = manager(true);
        let error = CodeModeHost::call_tool(
            &manager,
            "labby::gateway",
            json!({"action": "gateway.remove", "params": {"name": "x"}}),
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &bound_scope(),
            ExecCtx::none(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind, "input_required_unsupported");
        assert_eq!(provider.calls.lock().unwrap().len(), 1, "nothing retried");
    }
}
