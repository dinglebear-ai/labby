use serde::Deserialize;
use serde_json::{Value, json};

use crate::dispatch::error::ToolError;
use crate::dispatch::gateway::code_mode::{
    CodeModeCaller, CodeModeSourceLookup, CodeModeSurface, ToolScope,
};
use crate::dispatch::helpers::{action_schema, help_payload, lab_home, require_str, to_json};
use labby_codemode::CodeModeExecutionResponse;

use super::catalog::ACTIONS;
use super::execution::{execute_snippet_outcome, receipt_owner};
use super::store::{
    builtin_snippet_dir, code_for_snippet, create_promoted_user_snippet,
    create_user_snippet_guarded, list_snippets_with_diagnostics, remove_user_snippet,
    resolve_snippet, resolve_snippet_for_agent, set_snippet_access, validate_snippet_body,
    validate_snippet_name,
};

#[derive(Debug, Deserialize)]
struct CreateParams {
    name: String,
    body: String,
    description: Option<String>,
    #[serde(default)]
    force: bool,
    expected_digest: Option<String>,
    #[serde(default)]
    shadow_builtin: bool,
}

#[derive(Debug, Deserialize)]
struct ExecParams {
    name: Option<String>,
    /// Ephemeral local source submitted to a selected daemon; never published.
    body: Option<String>,
    #[serde(default)]
    source_format: super::store::SnippetSourceFormat,
    #[serde(default)]
    params: Value,
    expected_preview_fingerprint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ValidateParams {
    name: Option<String>,
    body: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessParams {
    name: String,
    allowed: bool,
}

#[derive(Debug, Deserialize)]
struct PromoteParams {
    execution_id: String,
    name: String,
    description: Option<String>,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    shadow_builtin: bool,
}

#[derive(Debug, Clone)]
pub struct SnippetDispatchContext {
    pub actor_key: Option<String>,
    /// Verified initiating principal, separate from the upstream OAuth subject.
    /// Optional actor telemetry and shared team credentials cannot own receipts.
    pub authenticated_principal: Option<String>,
    pub is_admin: bool,
    pub route_scope: String,
    pub capability_filter_fingerprint: String,
    /// Caller/route authority inherited by saved snippet execution. A snippet's
    /// own declaration may only narrow this scope, never widen it.
    pub execution_scope: ToolScope,
    /// Preserve the initiating surface's identity/capabilities all the way into
    /// Code Mode. Treating remote snippet calls as trusted-local would erase
    /// runtime ownership and OAuth-subject semantics.
    pub execution_caller: CodeModeCaller,
    pub execution_surface: CodeModeSurface,
}

pub(super) struct SnippetExecutionOutcome {
    pub(super) raw_response: CodeModeExecutionResponse,
    pub(super) display_response: CodeModeExecutionResponse,
    pub(super) receipt_status: String,
    /// `_meta` entries with the labels the run touched.
    pub(super) labels: serde_json::Map<String, Value>,
}

impl SnippetExecutionOutcome {
    pub(super) fn into_json(self) -> Result<Value, ToolError> {
        let mut response = to_json(self.display_response)?;
        response["receipt_status"] = json!(self.receipt_status);
        put_run_meta(&mut response, self.labels);
        Ok(response)
    }
}

/// Show a run's labels beside its answer. Over MCP [`take_run_meta`] moves them
/// to the result's own `_meta`, where the specification wants them.
fn put_run_meta(response: &mut Value, labels: serde_json::Map<String, Value>) {
    if !labels.is_empty() {
        response["_meta"] = Value::Object(labels);
    }
}

pub(crate) fn take_run_meta(response: &mut Value) -> serde_json::Map<String, Value> {
    match response
        .as_object_mut()
        .and_then(|response| response.remove("_meta"))
    {
        Some(Value::Object(labels)) => labels,
        _ => serde_json::Map::new(),
    }
}

/// The same for the error of a run.
pub(crate) fn take_error_meta(error: &mut ToolError) -> serde_json::Map<String, Value> {
    match error {
        ToolError::Contract { payload, .. } => match payload.extra.remove("_meta") {
            Some(Value::Object(labels)) => labels,
            _ => serde_json::Map::new(),
        },
        _ => serde_json::Map::new(),
    }
}

impl SnippetDispatchContext {
    #[must_use]
    pub fn trusted_local() -> Self {
        Self {
            actor_key: None,
            authenticated_principal: None,
            is_admin: true,
            route_scope: "root".to_string(),
            capability_filter_fingerprint: ToolScope::default().fingerprint(),
            execution_scope: ToolScope::default(),
            execution_caller: CodeModeCaller::TrustedLocal,
            execution_surface: CodeModeSurface::Cli,
        }
    }

    /// Whether an agent is asking. MCP callers are agents, and a snippet that
    /// is turned off does not exist for them. The HTTP API and the CLI are the
    /// surfaces of the person who owns the switch.
    #[must_use]
    pub fn is_agent(&self) -> bool {
        self.execution_surface == CodeModeSurface::Mcp
    }

    /// Scoped execution must retain the verified caller even without actor telemetry.
    pub fn validate_principal(&self) -> Result<(), ToolError> {
        if matches!(
            self.execution_caller.without_authority(),
            CodeModeCaller::TrustedLocal
        ) || self
            .authenticated_principal
            .as_deref()
            .is_some_and(|principal| !principal.trim().is_empty())
        {
            return Ok(());
        }
        Err(ToolError::Forbidden {
            message: "Scoped snippet requests require an authenticated initiating principal".into(),
            required_scopes: Vec::new(),
        })
    }
}

pub async fn dispatch(action: &str, params: Value) -> Result<Value, ToolError> {
    let manager = crate::dispatch::gateway::current_gateway_manager();
    dispatch_inner(manager.as_deref(), action, params, None, None).await
}

/// Every operation that executes, creates, or accesses owner-scoped records must
/// retain the surface's actual caller, route and capability ceiling. The ones
/// that name a saved snippet need the surface, because a snippet that is turned
/// off does not exist for agents.
pub fn requires_execution_context(action: &str) -> bool {
    uses_owner_records(action)
        || matches!(
            action,
            "snippets.get" | "snippets.validate" | "snippets.remove" | "snippets.set_agent_access"
        )
}

/// Operations that need a verified initiating principal.
fn uses_owner_records(action: &str) -> bool {
    matches!(
        action,
        "snippets.exec"
            | "snippets.list"
            | "snippets.create"
            | "snippets.fixture"
            | "snippets.test"
            | "snippets.promote"
            | "snippets.preview"
            | "snippets.replay"
            | "snippets.receipt"
            | "snippets.history"
            | "snippets.artifact"
    )
}

/// CLI mock tests have already loaded configuration but intentionally have no
/// gateway manager or upstream connections. Carry its source ceiling explicitly.
pub async fn dispatch_with_source_limit(
    action: &str,
    params: Value,
    max_source_bytes: usize,
) -> Result<Value, ToolError> {
    let manager = crate::dispatch::gateway::current_gateway_manager();
    dispatch_inner(
        manager.as_deref(),
        action,
        params,
        None,
        Some(max_source_bytes),
    )
    .await
}

pub async fn dispatch_with_manager_and_context(
    manager: &crate::dispatch::gateway::manager::GatewayManager,
    action: &str,
    params: Value,
    dispatch_context: Option<SnippetDispatchContext>,
) -> Result<Value, ToolError> {
    dispatch_inner(Some(manager), action, params, dispatch_context, None).await
}

pub(crate) fn dispatch_inner(
    manager: Option<&crate::dispatch::gateway::manager::GatewayManager>,
    action: &str,
    params: Value,
    dispatch_context: Option<SnippetDispatchContext>,
    source_limit_override: Option<usize>,
) -> impl Future<Output = Result<Value, ToolError>> + Send {
    // An unrelated exec/test arm must not embed its complete runner future in
    // every MCP, HTTP, and CLI caller, including metadata preview and replay.
    super::own_operation_future(|| {
        dispatch_inner_owned(
            manager,
            action,
            params,
            dispatch_context,
            source_limit_override,
        )
    })
}

async fn dispatch_inner_owned(
    manager: Option<&crate::dispatch::gateway::manager::GatewayManager>,
    action: &str,
    params: Value,
    dispatch_context: Option<SnippetDispatchContext>,
    source_limit_override: Option<usize>,
) -> Result<Value, ToolError> {
    if uses_owner_records(action)
        && let Some(context) = &dispatch_context
    {
        context.validate_principal()?;
    }
    let execution_scope = dispatch_context
        .as_ref()
        .map(|context| context.execution_scope.clone())
        .unwrap_or_default();
    within_loadout(action, &params, &execution_scope)?;
    let execution_caller = dispatch_context
        .as_ref()
        .map(|context| context.execution_caller.clone())
        .unwrap_or(CodeModeCaller::TrustedLocal);
    let execution_surface = dispatch_context
        .as_ref()
        .map(|context| context.execution_surface)
        .unwrap_or(CodeModeSurface::Cli);
    let agent = dispatch_context
        .as_ref()
        .is_some_and(SnippetDispatchContext::is_agent);
    match action {
        "help" => Ok(help_payload("snippets", ACTIONS)),
        "schema" => {
            let a = require_str(&params, "action")?;
            action_schema(ACTIONS, a)
        }
        "snippets.list" => {
            let mut list = store_operation(|home| {
                list_snippets_with_diagnostics(home, &builtin_snippet_dir())
            })
            .await?;
            if agent {
                list.retain_for_agents();
            }
            list.snippets
                .retain(|item| execution_scope.allows_snippet(&item.name));
            list.diagnostics
                .retain(|skipped| execution_scope.allows_snippet(&skipped.name));
            if dispatch_context
                .as_ref()
                .is_some_and(|ctx| !ctx.is_admin || !ctx.execution_caller.is_admin())
            {
                list.snippets
                    .retain(|item| item.source == super::store::SnippetSource::Builtin);
                for item in &mut list.snippets {
                    item.path = item.path.file_name().unwrap_or_default().into();
                    item.shadowed = false;
                }
                list.diagnostics.clear();
                list.diagnostics_omitted = 0;
            }
            to_json(list)
        }
        "snippets.fixture" => {
            Box::pin(super::fixtures::generate(manager, params, dispatch_context)).await
        }
        "snippets.history" | "snippets.artifact" => {
            super::history::dispatch(manager, action, params, dispatch_context).await
        }
        "snippets.preview" | "snippets.replay" => {
            super::preview::dispatch(manager, action, params, dispatch_context).await
        }
        "snippets.receipt" => {
            let id = require_str(&params, "execution_id")?;
            let manager = manager.ok_or_else(|| {
                ToolError::internal_message("snippet receipt lookup requires a gateway")
            })?;
            let context = dispatch_context.unwrap_or_else(SnippetDispatchContext::trusted_local);
            if !context.is_admin || !context.execution_caller.is_admin() {
                return Err(ToolError::Forbidden {
                    message: "snippet receipt lookup requires lab:admin".into(),
                    required_scopes: vec!["lab:admin".into()],
                });
            }
            to_json(
                manager
                    .snippet_receipt(&id, receipt_owner(&context))
                    .await?,
            )
        }
        "snippets.get" => {
            let name = require_str(&params, "name")?.to_owned();
            to_json(store_operation(move |home| resolve_for(home, &name, agent)).await?)
        }
        "snippets.create" => {
            let params: CreateParams = parse_params(params)?;
            // Any caller that may execute Code Mode may add a snippet;
            // replacing an existing one or shadowing a built-in stays with
            // owners and admins.
            if dispatch_context
                .as_ref()
                .is_some_and(|ctx| !ctx.execution_caller.can_execute())
            {
                return Err(ToolError::Forbidden {
                    message: "creating a snippet requires Code Mode execute authority (`lab`)"
                        .into(),
                    required_scopes: vec!["lab".into()],
                });
            }
            if (params.force || params.shadow_builtin)
                && dispatch_context
                    .as_ref()
                    .is_some_and(|ctx| !ctx.is_admin || !ctx.execution_caller.is_admin())
            {
                return Err(ToolError::Forbidden {
                    message: "replacing a snippet or shadowing a built-in requires lab:admin"
                        .into(),
                    required_scopes: vec!["lab:admin".into()],
                });
            }
            let builtins = builtin_snippet_dir();
            to_json(
                store_operation(move |home| {
                    create_user_snippet_guarded(
                        home,
                        &builtins,
                        &params.name,
                        &params.body,
                        params.description.as_deref(),
                        params.force,
                        params.expected_digest.as_deref(),
                        params.shadow_builtin,
                    )
                })
                .await?,
            )
        }
        "snippets.promote" => {
            let params: PromoteParams = parse_params(params)?;
            promote_snippet(manager, params, dispatch_context).await
        }
        "snippets.validate" => {
            let params: ValidateParams = parse_params(params)?;
            store_operation(move |home| {
                validate_snippet(home, params.name.as_deref(), params.body.as_deref(), agent)
            })
            .await
        }
        "snippets.remove" => {
            let name = require_str(&params, "name")?.to_owned();
            let builtins = builtin_snippet_dir();
            to_json(
                store_operation(move |home| {
                    if agent {
                        resolve_for(home, &name, agent)?;
                    }
                    remove_user_snippet(home, &builtins, &name)
                })
                .await?,
            )
        }
        "snippets.set_agent_access" => {
            let params: AccessParams = parse_params(params)?;
            to_json(
                store_operation(move |home| {
                    if agent {
                        resolve_for(home, &params.name, agent)?;
                    }
                    set_snippet_access(home, &builtin_snippet_dir(), &params.name, params.allowed)
                })
                .await?,
            )
        }
        "snippets.exec" => {
            let params: ExecParams = parse_params(params)?;
            let Some(name) = params.name else {
                return Err(missing_param("missing required parameter `name`", "name"));
            };
            if let Some(body) = params.body {
                if params.expected_preview_fingerprint.is_some() {
                    return Err(ToolError::InvalidParam {
                        message: "an inline source cannot use a saved-source preview guard".into(),
                        param: "expected_preview_fingerprint".into(),
                    });
                }
                let manager = manager.ok_or_else(|| {
                    ToolError::internal_message("inline snippet execution requires a gateway")
                })?;
                let context =
                    dispatch_context.unwrap_or_else(SnippetDispatchContext::trusted_local);
                let prepared = super::preview::prepare_source(
                    manager,
                    &name,
                    body,
                    params.source_format,
                    params.params,
                    &context,
                )
                .await?;
                return Box::pin(super::execution::execute_prepared_outcome(
                    manager, prepared, &context,
                ))
                .await?
                .into_json();
            }
            if let Some(expected) = params.expected_preview_fingerprint {
                return super::preview::guarded_exec(
                    manager,
                    &name,
                    params.params,
                    dispatch_context,
                    &expected,
                )
                .await;
            }
            let outcome = Box::pin(execute_snippet_outcome(
                manager,
                &name,
                params.params,
                &execution_scope,
                &execution_caller,
                execution_surface,
                dispatch_context.as_ref(),
            ))
            .await?;
            outcome.into_json()
        }
        "snippets.test" => {
            Box::pin(super::testing::test(
                manager,
                params,
                &execution_scope,
                &execution_caller,
                execution_surface,
                source_limit_override,
                dispatch_context.as_ref(),
            ))
            .await
        }
        unknown => Err(ToolError::UnknownAction {
            message: format!("unknown action `{unknown}` for service `snippets`"),
            valid: ACTIONS.iter().map(|a| a.name.to_string()).collect(),
            hint: None,
        }),
    }
}

/// A connection whose loadout lists its snippets has those and no others: it
/// cannot name another one, save one, or bring its own source to run.
fn within_loadout(action: &str, params: &Value, scope: &ToolScope) -> Result<(), ToolError> {
    if !scope.lists_snippets() || matches!(action, "help" | "schema") {
        return Ok(());
    }
    if matches!(action, "snippets.create" | "snippets.promote")
        || (action == "snippets.exec" && params.get("body").is_some_and(|body| !body.is_null()))
    {
        return Err(ToolError::Forbidden {
            message: "this connection holds only the snippets its loadout lists".into(),
            required_scopes: Vec::new(),
        });
    }
    match params.get("name").and_then(Value::as_str) {
        Some(name) => require_listed(scope, name),
        None => Ok(()),
    }
}

/// Refuse a snippet that the connection's loadout does not list.
pub(super) fn require_listed(scope: &ToolScope, name: &str) -> Result<(), ToolError> {
    if scope.allows_snippet(name) {
        return Ok(());
    }
    Err(ToolError::Sdk {
        sdk_kind: "not_found".into(),
        message: format!("snippet `{name}` not found"),
    })
}

/// Resolve a saved snippet for this kind of caller.
pub(super) fn resolve_for(
    home: &std::path::Path,
    name: &str,
    agent: bool,
) -> Result<super::store::ResolvedSnippet, ToolError> {
    if agent {
        resolve_snippet_for_agent(home, &builtin_snippet_dir(), name)
    } else {
        resolve_snippet(home, &builtin_snippet_dir(), name)
    }
}

// Filesystem reads and advisory file locks run on the blocking pool.
pub(super) async fn store_operation<T: Send + 'static>(
    operation: impl FnOnce(&std::path::Path) -> Result<T, ToolError> + Send + 'static,
) -> Result<T, ToolError> {
    let home = lab_home();
    tokio::task::spawn_blocking(move || operation(&home))
        .await
        .map_err(|error| {
            ToolError::internal_message(format!("snippet store worker failed: {error}"))
        })?
}

async fn promote_snippet(
    manager: Option<&crate::dispatch::gateway::manager::GatewayManager>,
    params: PromoteParams,
    dispatch_context: Option<SnippetDispatchContext>,
) -> Result<Value, ToolError> {
    validate_snippet_name(&params.name)?;
    let manager = manager.ok_or_else(|| ToolError::Sdk {
        sdk_kind: "gateway_unavailable".to_string(),
        message: "snippets.promote requires the live gateway manager source store".to_string(),
    })?;
    let context = dispatch_context.unwrap_or_else(SnippetDispatchContext::trusted_local);
    let source = manager
        .resolve_code_mode_source(
            &params.execution_id,
            &CodeModeSourceLookup {
                actor_key: context.actor_key,
                is_admin: context.is_admin,
                route_scope: context.route_scope,
                capability_filter_fingerprint: context.capability_filter_fingerprint,
            },
        )
        .await?;
    let builtins = builtin_snippet_dir();
    let code = source.code.clone();
    let info = store_operation(move |home| {
        create_promoted_user_snippet(
            home,
            &builtins,
            &params.name,
            &code,
            params.description.as_deref(),
            params.force,
            params.shadow_builtin,
        )
    })
    .await?;
    to_json(json!({
        "execution_id": source.execution_id,
        "source": {
            "created_at_ms": source.created_at_ms,
            "is_admin": source.is_admin,
            "surface": match source.surface {
                CodeModeSurface::Mcp => "mcp",
                CodeModeSurface::Cli => "cli",
                CodeModeSurface::Api => "api",
            },
            "route_scope": source.route_scope,
        },
        "snippet": info,
    }))
}

fn validate_snippet(
    home: &std::path::Path,
    name: Option<&str>,
    body: Option<&str>,
    agent: bool,
) -> Result<Value, ToolError> {
    if let Some(body) = body {
        let name = name.ok_or_else(|| {
            missing_param(
                "missing required parameter `name` when validating a body",
                "name",
            )
        })?;
        validate_snippet_name(name)?;
        validate_snippet_body(name, body)?;
        return to_json(json!({
            "valid": true,
            "name": name,
            "mode": "body",
        }));
    }

    let name =
        name.ok_or_else(|| missing_param("missing required parameter `name` or `body`", "name"))?;
    let snippet = resolve_for(home, name, agent)?;
    let _code = code_for_snippet(&snippet)?;
    to_json(json!({
        "valid": true,
        "name": snippet.name,
        "mode": "existing",
        "source": snippet.source,
        "path": snippet.path,
    }))
}

fn snippet_response_passed(response: &CodeModeExecutionResponse) -> bool {
    response.calls.iter().all(|call| call.ok)
        && response
            .result
            .as_ref()
            .and_then(|result| result.get("ok"))
            .and_then(Value::as_bool)
            .unwrap_or(true)
}

pub(super) fn snippet_test_result(
    name: String,
    outcome: SnippetExecutionOutcome,
) -> Result<Value, ToolError> {
    let passed = snippet_response_passed(&outcome.raw_response);
    let mut result = to_json(json!({
        "name": name,
        "passed": passed,
        "response": outcome.display_response,
        "receipt_status": outcome.receipt_status,
    }))?;
    put_run_meta(&mut result, outcome.labels);
    Ok(result)
}

fn parse_params<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, ToolError> {
    serde_json::from_value(params).map_err(|e| ToolError::InvalidParam {
        message: format!("invalid snippets params: {e}"),
        param: "params".to_string(),
    })
}

fn missing_param(message: &str, param: &str) -> ToolError {
    ToolError::MissingParam {
        message: message.to_string(),
        param: param.to_string(),
    }
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;
