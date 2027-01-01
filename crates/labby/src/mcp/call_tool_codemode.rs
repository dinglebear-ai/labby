//! Code Mode gateway tool branch of `call_tool`.
//!
//! Extracted from `server.rs` (bead `lab-kvji.24.1.5`) as inherent
//! `impl LabMcpServer` helpers. Each helper is reached only after the
//! service-name match in `call_tool_impl` and self-`return`s its result.
//! Owns the single definition of the Code Mode tool description renderer, plus
//! `string_array_arg`.
//!
//! This branch logs via `tracing` directly (not `trace_dispatch_outcome`)
//! and fires lightweight catalog-change detection around the broker call.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use labby_codemode::error::ToolError as CodeModeToolError;
use labby_codemode::{
    CodeModeExecutedCall, CodeModeExecutionError, CodeModeExecutionResponse, MAX_SOURCE_BYTES,
    RunProgress, SERVICE as CODE_MODE_SERVICE,
};
use labby_runtime::catalog_notify::SOURCE_MCP_CALL_CODEMODE;
use rmcp::ErrorData;
use rmcp::RoleServer;
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, MetaObject};
use rmcp::service::RequestContext;
use serde_json::Value;
use tokio::sync::Notify;

use crate::dispatch::error::ToolError as DispatchToolError;
use crate::dispatch::gateway::code_mode::{
    CodeModeBroker, CodeModeCaller, CodeModeCallerCapabilities, CodeModeExecutionSource,
    CodeModeHistoryEntry, CodeModeHistoryKind, JournalOwner, ToolScope, code_mode_execute_trace,
};
use crate::dispatch::gateway::manager::GatewayManager;
use crate::mcp::catalog::CODE_MODE_READ_TOOL_NAME;
use crate::mcp::context::{
    auth_context_from_extensions, code_mode_read_scope_allowed, tool_execute_scope_allowed,
};
use crate::mcp::envelope::build_error;
use crate::mcp::result_format::{
    code_mode_error_envelope, error_result_from_envelope, estimate_tokens, estimate_tokens_args,
    hash_arguments, tool_error_envelope,
};
use crate::mcp::server::LabMcpServer;
use crate::mcp::trace_context::request_trace_context;
use labby_gateway::labels::run_meta;

/// `_meta` entries with the labels a run touched; its followers need them too.
type LabelsMeta = serde_json::Map<String, Value>;
type SharedCodeModeResult = Result<CodeModeExecutionResponse, Box<CodeModeExecutionError>>;

/// How a leader's turn ended, as its followers see it.
#[derive(Clone)]
enum InflightCodeModeOutcome {
    /// The run ended by itself; its result, success or error, is everyone's.
    Finished(Box<SharedCodeModeResult>, LabelsMeta),
    /// The leader's own request went away first. That says nothing about the
    /// followers' requests, so one of them runs the code next.
    Abandoned,
}

struct InflightCodeModeExecution {
    leader_execution_id: String,
    /// What the leading run is doing, for its followers to report.
    progress: RunProgress,
    outcome: Mutex<Option<InflightCodeModeOutcome>>,
    notify: Notify,
}

static CODE_MODE_INFLIGHT: OnceLock<Mutex<HashMap<String, Arc<InflightCodeModeExecution>>>> =
    OnceLock::new();

fn code_mode_inflight() -> &'static Mutex<HashMap<String, Arc<InflightCodeModeExecution>>> {
    CODE_MODE_INFLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

enum InflightCodeModeRole {
    /// Executes for itself only: the run may write, so nobody may join it.
    Solo,
    /// Executes, and publishes its result to every follower.
    Leader(CodeModeInflightLeader),
    /// Waits for the leader's result instead of executing.
    Follower(Arc<InflightCodeModeExecution>),
}

/// What one request does once it stops waiting for identical runs.
enum CodeModeTurn {
    /// Executes, publishing to followers when it leads.
    Execute(Option<CodeModeInflightLeader>),
    /// Takes the result of the leader with this execution id.
    Joined(String, Box<SharedCodeModeResult>, LabelsMeta),
}

/// Decide whether this run may share one execution with identical concurrent
/// runs.
///
/// Only a run confined to verified read-only tools may. A run that can write
/// must execute once per request: five identical "add one" calls mean five
/// additions. The decision rests on what `scope` lets the run do, never on
/// what its source looks like.
fn code_mode_execution_role(
    scope: &ToolScope,
    key: String,
    execution_id: &str,
    progress: &RunProgress,
) -> InflightCodeModeRole {
    if scope.is_read_only() {
        begin_code_mode_execution(key, execution_id.to_string(), progress.clone())
    } else {
        InflightCodeModeRole::Solo
    }
}

/// Key under which identical concurrent read-only Code Mode runs share one
/// execution. See [`code_mode_execution_role`] for which runs may share.
///
/// Everything that can change what the run is allowed to do or whose
/// authority it runs under must be part of the key. That includes the
/// per-request context a caller carries (host-provider credential and request
/// id, Skills context, private-hop context): two runs from the same actor with
/// different contexts must each execute under their own. Context tokens are
/// hashed so no credential is kept in the in-flight map.
fn code_mode_dedup_key(
    route: &str,
    service: &str,
    actor: &str,
    capability_filter_fingerprint: &str,
    code_hash: &str,
    caller: &CodeModeCaller,
) -> String {
    let context = caller.host_context().map(|context| {
        serde_json::json!({
            "private":context.upstream_private_token, "skills":context.skill_context_token,
            "provider":caller.host_provider_token(), "request":caller.host_provider_request_id(),
        })
    });
    hash_arguments(&serde_json::json!([
        route,
        service,
        actor,
        capability_filter_fingerprint,
        code_hash,
        context,
        caller.subject(),
        caller.authority_token(),
        caller.can_read(),
        caller.can_execute(),
        caller.is_admin(),
        caller.can_use_snippets(),
    ]))
}

fn begin_code_mode_execution(
    key: String,
    execution_id: String,
    progress: RunProgress,
) -> InflightCodeModeRole {
    let mut inflight = code_mode_inflight()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = inflight.get(&key) {
        return InflightCodeModeRole::Follower(Arc::clone(existing));
    }
    let entry = Arc::new(InflightCodeModeExecution {
        leader_execution_id: execution_id,
        progress,
        outcome: Mutex::new(None),
        notify: Notify::new(),
    });
    inflight.insert(key.clone(), Arc::clone(&entry));
    InflightCodeModeRole::Leader(CodeModeInflightLeader {
        key,
        entry,
        completed: false,
    })
}

async fn await_code_mode_execution(entry: &InflightCodeModeExecution) -> InflightCodeModeOutcome {
    loop {
        // Register before checking the outcome so a completion between the
        // check and await cannot be missed.
        let notified = entry.notify.notified();
        if let Some(outcome) = entry
            .outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return outcome;
        }
        notified.await;
    }
}

/// The leading run of one in-flight entry. Dropping it without
/// [`Self::complete`] hands the turn to a follower.
struct CodeModeInflightLeader {
    key: String,
    entry: Arc<InflightCodeModeExecution>,
    completed: bool,
}

impl CodeModeInflightLeader {
    fn complete(mut self, result: &SharedCodeModeResult, labels: LabelsMeta) {
        self.publish(InflightCodeModeOutcome::Finished(
            Box::new(result.clone()),
            labels,
        ));
        self.completed = true;
    }

    fn publish(&self, outcome: InflightCodeModeOutcome) {
        // Remove the entry before waking anyone: a follower that takes the
        // next turn must not find this finished entry and join it again.
        code_mode_inflight()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key);
        *self
            .entry
            .outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
        self.entry.notify.notify_waiters();
    }
}

impl Drop for CodeModeInflightLeader {
    fn drop(&mut self) {
        if !self.completed {
            self.publish(InflightCodeModeOutcome::Abandoned);
        }
    }
}

struct StepBufferDropGuard {
    manager: Arc<GatewayManager>,
    execution_id: String,
    armed: bool,
}

/// Persist non-critical Code Mode telemetry after the MCP response path has
/// been released.
///
/// Step journaling, execution history, and source retention are deliberately
/// fail-open. Awaiting them after a run has already reached its wall-clock
/// deadline can make a valid Code Mode timeout indistinguishable from a
/// disconnected daemon to a downstream MCP client. Drain/persist in one
/// background task so the caller receives the execution result promptly.
fn spawn_code_mode_persistence(
    manager: &Arc<GatewayManager>,
    execution_id: String,
    journal_owner: JournalOwner,
    history_owner: [u8; 32],
    history: CodeModeHistoryEntry,
    source: Option<CodeModeExecutionSource>,
) {
    let manager = Arc::clone(manager);
    tokio::spawn(async move {
        manager
            .flush_step_journal(&execution_id, &journal_owner)
            .await;
        manager
            .record_code_mode_history(history_owner, history)
            .await;
        if let Some(source) = source {
            manager.record_code_mode_source(source).await;
        }
    });
}

impl StepBufferDropGuard {
    fn new(manager: Arc<GatewayManager>, execution_id: String) -> Self {
        Self {
            manager,
            execution_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StepBufferDropGuard {
    fn drop(&mut self) {
        if self.armed {
            self.manager.discard_step_buffer(&self.execution_id);
        }
    }
}

fn code_mode_call_metrics_json(calls: &[CodeModeExecutedCall]) -> String {
    let calls = calls
        .iter()
        .map(|call| {
            let (namespace, tool) = call.id.split_once("::").unwrap_or(("", call.id.as_str()));
            serde_json::json!({
                "id": call.id,
                "namespace": namespace,
                "tool": tool,
                "ok": call.ok,
                "elapsed_ms": call.elapsed_ms,
                "error_kind": call.error_kind,
            })
        })
        .collect::<Vec<_>>();
    serde_json::to_string(&calls).unwrap_or_else(|_| "[]".to_string())
}

pub(crate) fn string_array_arg(
    args: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Vec<String>, DispatchToolError> {
    let Some(value) = args.get(key) else {
        return Ok(Vec::new());
    };
    let values = value.as_array().ok_or_else(|| DispatchToolError::Sdk {
        sdk_kind: "invalid_param".to_string(),
        message: format!("`{key}` must be an array of strings when provided"),
    })?;
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(ToOwned::to_owned)
                .ok_or_else(|| DispatchToolError::Sdk {
                    sdk_kind: "invalid_param".to_string(),
                    message: format!("`{key}` entries must be strings"),
                })
        })
        .collect()
}

/// Read the `code` argument shared by every Code Mode entry point.
///
/// A present value of another JSON type is a type error; only an absent or
/// blank `code` is reported as empty.
pub(crate) fn code_arg(
    args: &JsonObject,
    max_source_bytes: usize,
) -> Result<&str, DispatchToolError> {
    let invalid = |message: String| DispatchToolError::InvalidParam {
        message,
        param: "code".to_string(),
    };
    let code = match args.get("code") {
        None => "",
        Some(value) => value
            .as_str()
            .ok_or_else(|| invalid("code must be a string".to_string()))?,
    };
    if code.trim().is_empty() {
        return Err(invalid("code must not be empty".to_string()));
    }
    let max_source_bytes = max_source_bytes.min(MAX_SOURCE_BYTES);
    if code.len() > max_source_bytes {
        return Err(invalid(format!(
            "code exceeds max length {max_source_bytes} bytes"
        )));
    }
    Ok(code)
}

/// Whether `name` is a namespace served by a built-in provider (Unraid Core or
/// a local provider) rather than a configured upstream. Owned by the crates
/// that implement those providers.
fn is_builtin_code_mode_namespace(name: &str) -> bool {
    name == labby_gateway::core_provider::CORE_PROVIDER_NAMESPACE
        || labby_codemode::LOCAL_PROVIDER_NAMESPACES.contains(&name)
}

/// The single error for a filter name the caller cannot use.
///
/// "Configured but outside this route" and "does not exist" deliberately
/// share this message and kind, so a route-scoped caller cannot probe for
/// upstreams outside its route. Guidance is built only from `visible`.
fn unavailable_upstream_error(requested: &str, visible: &BTreeSet<String>) -> DispatchToolError {
    DispatchToolError::Sdk {
        sdk_kind: "unknown_upstream".to_string(),
        message: format!(
            "Code Mode upstream `{}` is not available to this caller. {} Pass one of those names, or omit `upstreams` to use every upstream this caller can reach; codemode.search() lists their tools.",
            labby_codemode::display_name(requested),
            labby_codemode::unknown_namespace_guidance(requested, visible)
        ),
    }
}

/// Resolve a requested `upstreams`/`tools` namespace to a name the caller can
/// use.
///
/// Resolution only considers `visible` (the route-visible configured
/// upstreams) plus built-in provider namespaces the route allows: exact names
/// win, then a unique case/separator alias; an ambiguous alias fails closed
/// listing only visible names. Anything else is
/// [`unavailable_upstream_error`].
fn canonicalize_upstream_filter(
    requested: &str,
    visible: &BTreeSet<String>,
    route_allowed: Option<&BTreeSet<String>>,
) -> Result<String, DispatchToolError> {
    let requested = requested.trim();
    if requested.is_empty() {
        // Silently dropping an empty entry widens the run to every visible
        // upstream, which is the opposite of what the caller asked for.
        return Err(DispatchToolError::Sdk {
            sdk_kind: "invalid_param".to_string(),
            message: "Code Mode `upstreams`/`tools` entries must not be empty. Remove the empty entry, or omit the filter to use every upstream this caller can reach.".to_string(),
        });
    }
    if is_builtin_code_mode_namespace(requested)
        && route_allowed.is_none_or(|allowed| allowed.contains(requested))
    {
        return Ok(requested.to_string());
    }
    match labby_codemode::resolve_namespace_alias(requested, visible.iter().map(String::as_str)) {
        labby_codemode::NamespaceResolution::Resolved(name) => Ok(name.to_string()),
        // Labby's own services answer to `labby` where no configured upstream
        // owns that name; the run serves them only where its route allows.
        labby_codemode::NamespaceResolution::Unknown
            if route_allowed.is_none()
                && labby_gateway::gateway::code_mode::native::is_native_namespace(requested) =>
        {
            Ok(labby_gateway::gateway::code_mode::native::NATIVE_NAMESPACE.to_string())
        }
        labby_codemode::NamespaceResolution::Unknown => {
            Err(unavailable_upstream_error(requested, visible))
        }
        labby_codemode::NamespaceResolution::Ambiguous(matches) => Err(DispatchToolError::Sdk {
            sdk_kind: "invalid_param".to_string(),
            message: labby_codemode::ambiguous_namespace_message(requested, &matches),
        }),
    }
}

fn canonicalize_tool_filter(
    requested: &str,
    visible: &BTreeSet<String>,
    route_allowed: Option<&BTreeSet<String>>,
) -> Result<String, DispatchToolError> {
    let requested = requested.trim();
    let Some((namespace, tool)) = requested.split_once("::") else {
        if requested.is_empty() {
            return Err(DispatchToolError::Sdk {
                sdk_kind: "invalid_param".to_string(),
                message: "Code Mode `tools` entries must not be empty. Remove the empty entry, or omit the filter to use every tool this caller can reach.".to_string(),
            });
        }
        return Ok(requested.to_string());
    };
    let namespace = canonicalize_upstream_filter(namespace, visible, route_allowed)?;
    Ok(format!("{namespace}::{tool}"))
}

fn route_scoped_capability_filter(
    args: &JsonObject,
    route_allowed: Option<&BTreeSet<String>>,
    available_upstreams: &BTreeSet<String>,
) -> Result<ToolScope, DispatchToolError> {
    let visible = match route_allowed {
        Some(allowed) => allowed
            .intersection(available_upstreams)
            .cloned()
            .collect::<BTreeSet<_>>(),
        None => available_upstreams.clone(),
    };
    let requested_upstreams = string_array_arg(args, "upstreams")?
        .into_iter()
        .map(|name| canonicalize_upstream_filter(&name, &visible, route_allowed))
        .collect::<Result<Vec<_>, _>>()?;
    let tools = string_array_arg(args, "tools")?
        .into_iter()
        .map(|name| canonicalize_tool_filter(&name, &visible, route_allowed))
        .collect::<Result<Vec<_>, _>>()?;
    let Some(allowed) = route_allowed else {
        return Ok(ToolScope::new(requested_upstreams, tools));
    };
    let filter = if requested_upstreams.is_empty() {
        ToolScope::scoped_namespaces(allowed.iter().cloned().collect(), tools)
    } else {
        ToolScope::scoped_namespaces(requested_upstreams, tools)
    };
    Ok(filter)
}

pub(super) fn execution_caller_for_mcp(
    scopes: Option<&[String]>,
    sub: Option<String>,
    host: Option<(&str, &str)>,
    skills: Option<&str>,
) -> CodeModeCaller {
    let Some(scopes) = scopes else {
        return CodeModeCaller::TrustedLocal;
    };
    let capabilities = code_mode_capabilities_for_scopes(scopes);
    CodeModeCaller::Scoped {
        sub,
        capabilities,
        host_context: labby_codemode::CodeModeHostContext {
            skill_context_token: skills.map(ToOwned::to_owned),
            provider: host.map(
                |(token, request_id)| labby_codemode::CodeModeProviderContext {
                    token: token.to_owned(),
                    request_id: request_id.to_owned(),
                },
            ),
            upstream_private_token: None,
            shared_subject: false,
            installation_sign_ins: false,
            goes_first: false,
        },
    }
}

impl LabMcpServer {
    /// Retain request-bound grants until the native or saved Code Mode run has settled.
    pub(super) async fn mcp_code_mode_caller(
        &self,
        context: &RequestContext<RoleServer>,
        read_only: bool,
        capability_filter: ToolScope,
    ) -> (CodeModeCaller, ToolScope, impl Send + use<>) {
        let auth = auth_context_from_extensions(&context.extensions);
        #[cfg(feature = "skills")]
        let code_mode_skill_context_guard = if self.route_scope.exposes_skills() {
            match self.skill_registry_context(context).await {
                Ok(skill_context) => Some(crate::skills::facade::register_code_mode_skill_context(
                    skill_context,
                )),
                Err(error) => {
                    tracing::warn!(
                        surface = "mcp",
                        service = CODE_MODE_SERVICE,
                        action = "skills.context",
                        error = %error,
                        "Code Mode will omit request-bound Skills because the canonical context could not be captured"
                    );
                    None
                }
            }
        } else {
            None
        };

        #[cfg(feature = "skills")]
        let capability_filter = if auth.is_none() {
            capability_filter.with_request_skill_context(
                code_mode_skill_context_guard
                    .as_ref()
                    .map(|guard| guard.token()),
            )
        } else {
            capability_filter
        };

        #[cfg(feature = "skills")]
        let skill_token = code_mode_skill_context_guard
            .as_ref()
            .map(|guard| guard.token());
        #[cfg(not(feature = "skills"))]
        let skill_token = None;
        let sub = self
            .route_oauth_subject(
                self.request_subject(context)
                    .map(std::borrow::Cow::Borrowed),
            )
            .map(std::borrow::Cow::into_owned);
        let host = self
            .request_host_provider_token(context)
            .zip(self.request_host_provider_request_id(context));
        let mut caller =
            execution_caller_for_mcp(auth.map(|a| a.scopes.as_slice()), sub, host, skill_token);
        // A Team-bound route's subject is the team's credential subject, the
        // same for every member, so it must not own retrievable artifacts.
        if self.route_scope.bound_team_id().is_some()
            && let CodeModeCaller::Scoped { host_context, .. } = &mut caller
        {
            host_context.shared_subject = true;
        }
        if let CodeModeCaller::Scoped { host_context, .. } = &mut caller {
            host_context.goes_first = context
                .client_info()
                .is_some_and(|client| labby_codemode::client_goes_first(&client.name));
        }
        // On a Team's route the subject above is the Team's, and stays.
        if self.route_scope.bound_team_id().is_none()
            && auth.is_some_and(labby_auth::auth_context::AuthContext::is_static_token_agent)
            && let CodeModeCaller::Scoped { host_context, .. } = &mut caller
        {
            host_context.installation_sign_ins = true;
        }
        // Capture the real transport identity for first-party personal OAuth.
        // Team-bound routes deliberately do not receive this context: their
        // gateway credential subject is not the caller's personal identity.
        let personal_authority = if !read_only && self.route_scope.bound_team_id().is_none() {
            match (
                auth,
                crate::mcp::context::verified_identity_from_extensions(&context.extensions),
            ) {
                (Some(auth), Some(identity))
                    if auth
                        .scopes
                        .iter()
                        .any(|scope| matches!(scope.as_str(), "lab" | "lab:admin")) =>
                {
                    Some(
                        crate::dispatch::code_mode_authority::register_personal_authority(
                            Arc::clone(&self.access_runtime),
                            identity.clone(),
                            crate::access::AuthorityCeiling::from_auth_context(auth),
                            auth.sub.clone(),
                            self.route_scope.allowed_upstreams().cloned(),
                        ),
                    )
                }
                _ => None,
            }
        } else {
            None
        };
        let caller = match personal_authority.as_ref() {
            Some(authority) => CodeModeCaller::WithAuthority {
                caller: Box::new(caller),
                authority_token: authority.token().to_owned(),
            },
            None => caller,
        };
        // Labby's own services join this run under the `labby` namespace with
        // this request's own authority, under the same predicate that takes
        // their routers off `tools/list`.
        let native_request = self
            .peer_contract_for_request(context)
            .code_mode_native_reachable()
            .await
            .then(|| crate::mcp::codemode_native::register_native_request(self, context));
        let capability_filter = capability_filter
            .with_request_native_context(native_request.as_ref().map(|guard| guard.token()));

        (
            caller,
            capability_filter,
            (
                native_request,
                personal_authority,
                #[cfg(feature = "skills")]
                code_mode_skill_context_guard,
            ),
        )
    }

    /// `codemode` gateway tool branch. Self-returns.
    pub(crate) async fn call_tool_codemode_impl(
        &self,
        service: &str,
        args: &JsonObject,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let started = Instant::now();
        let input_tokens = estimate_tokens_args(args);
        let subject = self.request_subject_log_tag(context);
        let actor_key = self.request_actor_key(context);
        let auth = auth_context_from_extensions(&context.extensions);
        let read_only = service == CODE_MODE_READ_TOOL_NAME;
        let scope_allowed = if read_only {
            code_mode_read_scope_allowed(auth)
        } else {
            tool_execute_scope_allowed(auth)
        };
        if !scope_allowed {
            let required_scopes = if read_only {
                vec![
                    "lab:read".to_string(),
                    "lab".to_string(),
                    "lab:admin".to_string(),
                ]
            } else {
                vec!["lab".to_string(), "lab:admin".to_string()]
            };
            let err = DispatchToolError::Forbidden {
                message: format!(
                    "{service} requires one of scopes: {}",
                    required_scopes.join(", ")
                ),
                required_scopes,
            };
            tracing::warn!(
                surface = "mcp",
                service = %service,
                action = "call_tool",
                subject,
                actor_key,
                actor_label = subject,
                agent_kind = "agent",
                elapsed_ms = started.elapsed().as_millis(),
                input_tokens,
                kind = "forbidden",
                "gateway codemode denied by scope"
            );
            let env = tool_error_envelope(service, "call_tool", &err);
            return Ok(error_result_from_envelope(env));
        }
        let Some(manager) = &self.gateway_manager else {
            let envelope = build_error(
                service,
                "call_tool",
                "unknown_tool",
                "codemode is not enabled",
            );
            return Ok(error_result_from_envelope(envelope));
        };
        if !self.route_team_credentials_current().await {
            let envelope = build_error(
                service,
                "call_tool",
                "forbidden",
                "Gateway credential is unavailable",
            );
            return Ok(error_result_from_envelope(envelope));
        }
        let link_hops =
            labby_gateway::upstream::pool::linked_wire::marked_hops(Some(&context.meta))
                .unwrap_or(0);
        if let Err(err) = crate::mcp::linked_labby::check_hops(service, link_hops) {
            let env = tool_error_envelope(service, "call_tool", &err);
            return Ok(error_result_from_envelope(env));
        }
        let config = manager.code_mode_config().await;
        // A programmatic client may request a larger envelope through request
        // `_meta` (never tool arguments); agents keep the configured budget.
        let response_budget = match response_budget::resolve(&config, &context.meta) {
            Ok(budget) => budget,
            Err(error) => {
                tracing::warn!(
                    surface = "mcp",
                    service = CODE_MODE_SERVICE,
                    code_mode_tool = %service,
                    action = "call_tool.response_budget",
                    subject,
                    actor_key,
                    kind = "invalid_param",
                    error = %error,
                    "gateway codemode rejected response budget request"
                );
                return Ok(response_budget::error_result(service, &config, &error));
            }
        };
        let config = if response_budget.requested {
            config.with_response_budget(response_budget)
        } else {
            config
        };
        let notice_budget = config.response_envelope_max_bytes();
        let max_source_bytes = config.max_source_bytes.min(MAX_SOURCE_BYTES);
        let code = match code_arg(args, max_source_bytes) {
            Ok(code) => code,
            Err(err) => {
                let env = tool_error_envelope(service, "call_tool", &err);
                return Ok(error_result_from_envelope(env));
            }
        };
        let mut available_upstreams = manager.upstream_names().await;
        available_upstreams.retain(|name| self.route_scope.allows_upstream(name));
        // A filter may name what is behind a linked Labby this route allows.
        let protected = self.route_scope.protected_upstreams();
        let linked = if args.contains_key("upstreams") || args.contains_key("tools") {
            self.linked_filter_names(context).await
        } else {
            BTreeSet::new()
        };
        let route_allowed = protected.map(|allowed| allowed.union(&linked).cloned().collect());
        available_upstreams.extend(linked);
        let capability_filter = match route_scoped_capability_filter(
            args,
            route_allowed.as_ref(),
            &available_upstreams,
        ) {
            Ok(filter) => filter.with_link_namespaces(protected.cloned()),
            Err(err) => {
                let env = tool_error_envelope(service, "call_tool", &err);
                return Ok(error_result_from_envelope(env));
            }
        };
        let capability_filter = self
            .route_scope
            .limit_tool_scope(capability_filter)
            .with_resources_visible(self.route_scope.exposes_resources());
        let capability_filter = if read_only {
            capability_filter.read_only()
        } else {
            capability_filter
        };
        let mut capability_filter =
            Box::pin(self.bind_linked_scope(capability_filter, context)).await;
        capability_filter.set_link_hops(link_hops);
        let code_hash = hash_arguments(&Value::String(code.to_string()));
        // V4: random component so a crashing/restarting host can never mint a
        // colliding id (mirror runtime.ts:360 `exec_<ts>_<uuid>`).
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let execution_id = format!("exec_{now_ms:016}_{}", ulid::Ulid::new());
        let mut step_buffer_guard =
            StepBufferDropGuard::new(Arc::clone(manager), execution_id.clone());
        let capability_filter_fingerprint = capability_filter.fingerprint();
        tracing::debug!(
            surface = "mcp",
            service = CODE_MODE_SERVICE,
            code_mode_tool = %service,
            action = "call_tool",
            subject,
            actor_key,
            actor_label = subject,
            agent_kind = "agent",
            code_hash = %code_hash,
            input_tokens,
            response_budget_requested = response_budget.requested,
            max_response_bytes = response_budget.max_response_bytes,
            "gateway codemode start"
        );

        let (caller, capability_filter, _request_grants) = self
            .mcp_code_mode_caller(context, read_only, capability_filter)
            .await;
        let native_token = capability_filter
            .request_native_context()
            .map(str::to_owned);

        // Per-run caller identity stamped onto journal rows at the flush
        // boundary (captured once, not per step). Fingerprint is cloned here
        // because `capability_filter` is moved into `execute()` below.
        let journal_owner = JournalOwner {
            actor_key: Some(crate::dispatch::snippets::execution_owner_key(
                actor_key,
                self.request_subject(context),
                &caller,
            )),
            route_scope: self.route_scope.label(),
            capability_filter_fingerprint: Some(capability_filter_fingerprint.clone()),
        };

        let notice_control = match notices::prepare(self, args, context, read_only).await {
            Ok(control) => control,
            Err(error) => {
                let envelope =
                    build_error(service, "notifications", error.kind(), &error.to_string());
                return Ok(error_result_from_envelope(envelope));
            }
        };
        let input_handle = context
            .extensions
            .get::<crate::mcp::codemode_input::CodeModeInputHandle>()
            .cloned();
        let progress = crate::mcp::codemode_progress::of(context);
        let mut broker =
            CodeModeBroker::new(Some(manager.as_ref())).with_progress(progress.clone());
        if let Some(handle) = &input_handle {
            let input: Arc<dyn labby_codemode::CodeModeInputBroker> = handle.0.clone();
            broker = broker.with_input_broker(input);
        }
        let a2ui_client = crate::mcp::a2ui_extension::client_settings(context);
        broker = broker.with_a2ui_client(a2ui_client.clone());
        if let Some(page) = self.run_approval_page(context).await {
            broker = broker.with_approval_page(page);
        }
        if let Some(crate::mcp::codemode_record::CodeModeRecordHandle(record)) =
            context.extensions.get()
        {
            record.describe(&execution_id, capability_filter.is_read_only());
            let record = Arc::clone(record);
            broker = broker.with_recorder(record);
        }
        // What a hosted agent saves shows beside its chat.
        let hosted = crate::mcp::context::access_token_id_from_extensions(&context.extensions)
            .and_then(crate::dispatch::agent_host::artifact_saved);
        if let Some((_, saved)) = &hosted {
            broker = broker.with_artifact_saved(Arc::clone(saved));
        }

        let dedup_key = code_mode_dedup_key(
            &self.route_scope.label(),
            service,
            &hex::encode(self.code_mode_history_owner(context)),
            &capability_filter_fingerprint,
            &code_hash,
            &caller,
        ) + &response_budget::dedup_suffix(response_budget)
            // One person can call with and without an administrator's reach.
            + if capability_filter.omits_admin_namespaces() { "|member" } else { "" }
            // A run that can ask the caller for input must not be shared
            // with a caller that cannot answer, or the other way around.
            + if input_handle.is_some() { "|input" } else { "" }
            // Nor with one that has more links left to go through.
            + &if link_hops > 0 { format!("|{link_hops} hops") } else { String::new() }
            // Nor with a client that draws something else.
            + &a2ui_client.map_or_else(String::new, |settings| {
                format!("|{}", labby_runtime::artifacts::canonical_json::digest(&settings).unwrap_or_default())
            })
            // Nor with another session, whose chat shows what the run saves.
            + &hosted.map_or_else(String::new, |(session, _)| format!("|{session}"));
        let cancellation_error = || {
            CodeModeExecutionError::from(CodeModeToolError::contract(
                "cancelled",
                "Code Mode request cancelled",
                Default::default(),
                None,
                None,
                Some(labby_runtime::agent_error::AgentSideEffectRisk::Possible),
            ))
        };
        // Wait on an identical run, or take the turn to execute. A follower
        // whose leader's request went away comes back for the next turn.
        let turn = loop {
            let entry = match code_mode_execution_role(
                &capability_filter,
                dedup_key.clone(),
                &execution_id,
                &progress,
            ) {
                InflightCodeModeRole::Solo => break CodeModeTurn::Execute(None),
                InflightCodeModeRole::Leader(leader) => break CodeModeTurn::Execute(Some(leader)),
                InflightCodeModeRole::Follower(entry) => entry,
            };
            tracing::info!(
                surface = "mcp",
                service = CODE_MODE_SERVICE,
                code_mode_tool = %service,
                action = "call_tool.deduplicate",
                subject,
                actor_key,
                actor_label = subject,
                agent_kind = "agent",
                code_hash = %code_hash,
                leader_execution_id = %entry.leader_execution_id,
                "joining identical in-flight read-only Code Mode execution"
            );
            progress.follow(&entry.progress);
            let outcome = tokio::select! {
                biased;
                () = context.ct.cancelled() => {
                    InflightCodeModeOutcome::Finished(
                        Box::new(Err(Box::new(cancellation_error()))),
                        LabelsMeta::new(),
                    )
                }
                outcome = await_code_mode_execution(&entry) => outcome,
            };
            if let InflightCodeModeOutcome::Finished(result, labels) = outcome {
                break CodeModeTurn::Joined(entry.leader_execution_id.clone(), result, labels);
            }
            progress.unfollow();
        };
        // A joined run is persisted by the leader that executed it.
        let executes = matches!(&turn, CodeModeTurn::Execute(_));
        let run_labels = broker.labels();
        let (execution_id, broker_result, labels) = match turn {
            CodeModeTurn::Joined(leader_execution_id, result, labels) => {
                (leader_execution_id, *result, labels)
            }
            CodeModeTurn::Execute(leader) => {
                // Keep runner state out of the enclosing MCP dispatch future.
                // The runner's catalog lookups share the same Tokio worker.
                let execution = Box::pin(broker.execute_with_trace_context(
                    code,
                    caller,
                    self.code_mode_surface(),
                    config,
                    capability_filter,
                    Some(Arc::<str>::from(execution_id.as_str())),
                    request_trace_context(&context.extensions),
                ));
                let result = tokio::select! {
                    biased;
                    () = context.ct.cancelled() => {
                        // Only this request was cancelled: a follower goes on.
                        drop(leader);
                        Err(Box::new(cancellation_error()))
                    }
                    result = execution => {
                        // Box before publishing: complete() shares the aliased
                        // SharedCodeModeResult with every waiter.
                        let result = result.map_err(Box::new);
                        if let Some(leader) = leader {
                            leader.complete(&result, run_meta(&run_labels));
                        }
                        result
                    }
                };
                (execution_id, result, run_meta(&run_labels))
            }
        };
        self.notify_possible_tool_change(SOURCE_MCP_CALL_CODEMODE)
            .await;
        let mut response = match broker_result {
            Ok(response) => response,
            Err(err) => {
                let calls = err.calls().to_vec();
                let code_mode_calls = code_mode_call_metrics_json(&calls);
                let error_kind = err.kind().to_string();
                let elapsed_ms = started.elapsed().as_millis();
                tracing::warn!(
                    surface = "mcp",
                    service = CODE_MODE_SERVICE,
                    code_mode_tool = %service,
                    action = "call_tool",
                    subject,
                    actor_key,
                    actor_label = subject,
                    agent_kind = "agent",
                    code_hash = %code_hash,
                    call_count = calls.len(),
                    code_mode_calls = %code_mode_calls,
                    elapsed_ms,
                    input_tokens,
                    output_tokens = 0,
                    kind = error_kind.as_str(),
                    "gateway codemode failed"
                );
                let call_error = err.into_call_error();
                if executes {
                    spawn_code_mode_persistence(
                        manager,
                        execution_id.clone(),
                        journal_owner.clone(),
                        self.code_mode_history_owner(context),
                        CodeModeHistoryEntry {
                            execution_id: Some(execution_id.clone()),
                            seq: 0,
                            route_scope: self.route_scope.label(),
                            kind: CodeModeHistoryKind::Execute,
                            ok: false,
                            elapsed_ms,
                            input_tokens: Some(input_tokens),
                            output_tokens: Some(0),
                            error_kind: Some(error_kind.clone()),
                            calls: calls.clone(),
                            match_count: None,
                        },
                        None,
                    );
                }
                step_buffer_guard.disarm();
                let env = code_mode_error_envelope(service, "call_tool", &call_error);
                // Failures carry a structured trace too — otherwise the inline
                // inspector renders nothing for a failed run (the error text
                // block is host-consumed, not widget-consumed).
                let structured = serde_json::json!({
                    "kind": "code_mode_execute_trace",
                    "call_count": calls.len(),
                    "calls": calls,
                    "error_kind": error_kind,
                    "error": call_error,
                    "execution_id": execution_id,
                    "elapsed_ms": elapsed_ms as u64,
                    "input_tokens": input_tokens as u64,
                    "output_tokens": 0,
                    "result_shape": { "type": "undefined" },
                    // `logs_count` is required by `code_mode_trace_output_schema`;
                    // this is internal consistency for trace consumers (the
                    // inline inspector reads structuredContent on both paths),
                    // not spec conformance — the trace is `isError` and exempt.
                    "logs_count": 0,
                });
                let mut result = CallToolResult::error(vec![ContentBlock::text(env.to_string())]);
                result.structured_content = Some(structured);
                super::labels::label_run(&mut result, labels, notice_budget);
                bound_upstream_content(&mut result, notice_budget);
                notice_control.attach(&mut result, notice_budget).await;
                return Ok(result);
            }
        };
        step_buffer_guard.disarm();
        response.execution_id = Some(execution_id.clone());

        // Preserve the last upstream widget both in the structured trace and
        // on the final CallToolResult. The result metadata lets the host render
        // the actual nested MCP App; trace-only capture leaves the app session
        // open but unreachable from the client.
        let captured_resource_uri = response.ui.as_ref().and_then(|ui| ui.resource_uri());
        if response.ui.is_some() {
            tracing::info!(
                surface = "mcp",
                service = CODE_MODE_SERVICE,
                code_mode_tool = %service,
                action = "mcp_app.capture",
                subject,
                actor_key,
                actor_label = subject,
                agent_kind = "agent",
                resource_uri = captured_resource_uri.unwrap_or("<unknown>"),
                "captured upstream MCP App widget metadata in codemode trace"
            );
        }
        let output = serde_json::to_string(&response).unwrap_or_else(|_| "{}".to_string());
        let output_tokens = estimate_tokens(&output);
        let is_admin = auth.is_none_or(|auth| auth.scopes.iter().any(|scope| scope == "lab:admin"));
        if executes {
            let source = if is_admin && code.len() <= max_source_bytes {
                Some(CodeModeExecutionSource {
                    execution_id: execution_id.clone(),
                    created_at_ms: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|duration| duration.as_millis() as i64)
                        .unwrap_or_default(),
                    actor_key: actor_key.map(ToOwned::to_owned),
                    is_admin,
                    route_scope: self.route_scope.label(),
                    surface: self.code_mode_surface(),
                    capability_filter_fingerprint,
                    code: code.to_string(),
                })
            } else {
                None
            };
            spawn_code_mode_persistence(
                manager,
                execution_id.clone(),
                journal_owner,
                self.code_mode_history_owner(context),
                CodeModeHistoryEntry {
                    execution_id: Some(execution_id.clone()),
                    seq: 0,
                    route_scope: self.route_scope.label(),
                    kind: CodeModeHistoryKind::Execute,
                    ok: true,
                    elapsed_ms: started.elapsed().as_millis(),
                    input_tokens: Some(input_tokens),
                    output_tokens: Some(output_tokens),
                    error_kind: None,
                    calls: response.calls.clone(),
                    match_count: None,
                },
                source,
            );
        }
        let mut structured = code_mode_execute_trace(&response);
        if let Some(object) = structured.as_object_mut() {
            object.insert(
                "execution_id".to_string(),
                Value::String(execution_id.clone()),
            );
            object.insert(
                "elapsed_ms".to_string(),
                Value::from(started.elapsed().as_millis() as u64),
            );
            object.insert("input_tokens".to_string(), Value::from(input_tokens as u64));
            object.insert(
                "output_tokens".to_string(),
                Value::from(output_tokens as u64),
            );
        }
        let trace_result_type = structured
            .get("result_shape")
            .and_then(|shape| shape.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("<unknown>");
        let trace_has_result = structured.get("result").is_some();
        let shape_truncated = response
            .result_shaping
            .as_ref()
            .map(|shape| shape.truncated)
            .unwrap_or(false);
        let legacy_truncated = response
            .result
            .as_ref()
            .and_then(|result| result.get("truncated"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let truncated = shape_truncated || legacy_truncated;
        let result_shape_policy = response
            .result_shaping
            .as_ref()
            .and_then(|shape| serde_json::to_value(shape.policy).ok())
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_else(|| "legacy".to_string());
        tracing::info!(
            surface = "mcp",
            service = CODE_MODE_SERVICE,
            code_mode_tool = %service,
            action = "call_tool",
            subject,
            actor_key,
            actor_label = subject,
            agent_kind = "agent",
            code_hash = %code_hash,
            call_count = response.calls.len(),
            code_mode_calls = %code_mode_call_metrics_json(&response.calls),
            artifact_writes = response.artifacts.len(),
            truncated,
            result_shape_policy,
            elapsed_ms = started.elapsed().as_millis(),
            input_tokens,
            output_tokens,
            trace_has_result,
            trace_result_type,
            captured_ui_resource_uri = captured_resource_uri.unwrap_or("<none>"),
            "gateway codemode ok"
        );
        let mut result = code_mode_result(
            output,
            structured,
            &response,
            self.route_scope.exposes_resources(),
        );
        response_budget::echo(&mut result, response_budget);
        super::labels::label_run(&mut result, labels, notice_budget);
        bound_upstream_content(&mut result, notice_budget);
        notice_control.attach(&mut result, notice_budget).await;
        // After what the response budget bounds: a surface is the client's to
        // draw, and has a limit of its own.
        if let Some(drawn) = response.ui.as_ref().and_then(|ui| ui.a2ui.as_ref())
            && (drawn.layouts.is_empty() || self.route_scope.exposes_resources())
        {
            // Boxed: it reads layouts, and this future is large already.
            Box::pin(self.attach_code_mode_surface(&mut result, drawn, &subject, context)).await;
        }
        if let Some(token) = &native_token {
            let pictures = crate::mcp::codemode_native::take_pictures(token);
            result.content.extend(pictures);
        }
        Ok(result)
    }
}

pub(crate) fn code_mode_capabilities_for_scopes(scopes: &[String]) -> CodeModeCallerCapabilities {
    let is_admin = scopes.iter().any(|scope| scope == "lab:admin");
    let can_execute = scopes
        .iter()
        .any(|scope| matches!(scope.as_str(), "lab" | "lab:admin"));
    CodeModeCallerCapabilities {
        can_read: scopes
            .iter()
            .any(|scope| matches!(scope.as_str(), "lab:read" | "lab" | "lab:admin")),
        can_execute,
        // Snippets run with the caller's own tool authority, so any caller
        // that may execute Code Mode may also run snippets.
        can_use_snippets: can_execute,
        is_admin,
    }
}

fn call_result_with_structured(
    text: String,
    structured: Value,
    ui_meta: Option<MetaObject>,
) -> CallToolResult {
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    result.structured_content = Some(structured);
    result.meta = ui_meta;
    result
}

fn code_mode_result(
    text: String,
    structured: Value,
    response: &CodeModeExecutionResponse,
    expose_resource_ui: bool,
) -> CallToolResult {
    let ui_meta = expose_resource_ui
        .then_some(response.ui.as_ref())
        .flatten()
        .and_then(|ui| ui.ui_meta.clone())
        .map(|ui| MetaObject(serde_json::Map::from_iter([("ui".to_string(), ui)])));
    call_result_with_structured(text, structured, ui_meta)
}

mod description;
pub(super) mod notices;

#[cfg(test)]
pub(crate) use description::CODE_MODE_DESCRIPTION_MAX_BYTES;
pub(crate) use description::{
    CodeModeDescriptionVariant, CodeModeExampleCall, CodeModeUpstreamDescription,
    code_mode_tool_description,
};

#[cfg(test)]
mod tests;

pub(super) mod response_budget;
mod upstream_budget;
use upstream_budget::bound_upstream_content;
