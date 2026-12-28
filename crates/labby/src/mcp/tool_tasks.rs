//! MCP Task handles for long-running Labby tool calls (Code Mode).
//!
//! A tasks-negotiated `codemode` call that outlives the `code_mode.task_after_ms` setting (2 s by default) is
//! returned as a `CreateTaskResult`; the run keeps going in this process and
//! its result is read with `tasks/get`. Handles are process-scoped and not
//! durable: a restart drops them. They are owned by the creating credential
//! and route, and expire after [`TOOL_TASK_TTL_MS`].

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

#[cfg(feature = "gateway")]
use rmcp::model::ProtocolVersion;
use rmcp::model::{DetailedTask, GetTaskResult, TaskStatus};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};

use crate::mcp::server::LabMcpServer;

#[cfg(feature = "gateway")]
#[path = "tool_tasks/rolling_receipts.rs"]
mod rolling_receipts;

pub(crate) const TOOL_TASK_PREFIX: &str = "labby:tooltask:";
/// Default inline window (`code_mode.task_after_ms`); configured per gateway.
#[cfg(all(test, feature = "gateway"))]
pub(crate) const CODEMODE_TASK_AFTER: std::time::Duration = std::time::Duration::from_millis(
    labby_runtime::gateway_config::DEFAULT_CODE_MODE_TASK_AFTER_MS,
);
/// Lifetime advertised for a tool task. Ten minutes is several times the
/// default 180 s Code Mode run limit, leaving time to read the result, while
/// keeping retained results short-lived (rmcp keeps a terminal task for one
/// more TTL window as a polling grace period, so at most ~20 minutes).
#[cfg(feature = "gateway")]
pub(crate) const TOOL_TASK_TTL_MS: u64 = 10 * 60 * 1000;
/// Promoted runs one owner may have in flight; further slow runs stay inline,
/// so the request itself keeps bounding that caller's concurrency.
#[cfg(feature = "gateway")]
pub(crate) const MAX_TOOL_TASKS_PER_OWNER: usize = 4;
#[cfg(feature = "gateway")]
pub(crate) const POLL_INTERVAL_MS: u64 = 1000;

/// Whether this request's client negotiated the MCP Tasks extension.
#[cfg(feature = "gateway")]
pub(crate) fn tasks_negotiated(context: &RequestContext<RoleServer>) -> bool {
    context
        .meta
        .protocol_version()
        .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
        && context
            .meta
            .client_capabilities()
            .is_some_and(|capabilities| capabilities.supports_tasks())
}

/// rmcp's `TaskManager` owns status, results, TTL, and cancellation; this
/// adds only the owner binding Labby enforces and a per-owner in-flight cap.
#[derive(Default)]
pub(crate) struct ToolTaskRegistry {
    manager: rmcp::task_manager::TaskManager,
    #[cfg(feature = "gateway")]
    receipts: rolling_receipts::PromotedReceipts,
    /// Task id to (owner, retain-until). rmcp keeps a task for its TTL plus
    /// one more TTL window, so each entry lives as long as its own task can.
    owners: Mutex<HashMap<String, (String, Instant)>>,
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    in_flight: Mutex<HashMap<String, usize>>,
}

fn not_found() -> ErrorData {
    ErrorData::invalid_params("task not found", None)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl ToolTaskRegistry {
    /// TaskManager id for a prefixed wire id the caller owns. Entries whose
    /// task rmcp has already evicted are dropped here.
    fn owned(&self, task_id: &str, owner: &str) -> Result<String, ErrorData> {
        let id = task_id
            .strip_prefix(TOOL_TASK_PREFIX)
            .ok_or_else(not_found)?;
        let mut owners = lock(&self.owners);
        if owners.get(id).map(|(key, _)| key.as_str()) != Some(owner) {
            return Err(not_found());
        }
        if self.manager.get_task(id).is_err() {
            owners.remove(id);
            return Err(not_found());
        }
        Ok(id.to_owned())
    }

    fn detailed(&self, task_id: &str, owner: &str) -> Result<DetailedTask, ErrorData> {
        let id = self.owned(task_id, owner)?;
        let mut detailed = self.manager.get_task(&id).map_err(|_| not_found())?;
        detailed.task.task_id = format!("{TOOL_TASK_PREFIX}{id}");
        Ok(detailed)
    }

    #[cfg(all(test, feature = "gateway"))]
    pub(crate) fn owner_count(&self) -> usize {
        lock(&self.owners).len()
    }
}

#[cfg(feature = "gateway")]
mod promote {
    use std::future::Future;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use futures::FutureExt as _;
    use futures::StreamExt as _;
    use rmcp::model::{CallToolResponse, CallToolResult, CreateTaskResult};
    use rmcp::service::RequestContext;
    use rmcp::task_manager::{TaskExit, TaskOptions};
    use rmcp::{ErrorData, RoleServer};
    use tokio_util::sync::CancellationToken;
    use tracing::Instrument as _;

    use super::{
        MAX_TOOL_TASKS_PER_OWNER, POLL_INTERVAL_MS, TOOL_TASK_PREFIX, TOOL_TASK_TTL_MS, lock,
    };
    use crate::mcp::codemode_input::{InputAsk, serve_ask_on_task};
    use crate::mcp::codemode_input_inline::{InlineInput, RunFuture, run_with_inline_input};
    use crate::mcp::runtime::McpRouteRuntime;
    use crate::mcp::server::{LabMcpServer, LabRequestCancellation};

    type Outcome = Result<CallToolResult, ErrorData>;

    /// One reserved in-flight slot; released when the promoted run ends,
    /// including when rmcp aborts it at its TTL.
    struct Slot {
        runtime: Arc<McpRouteRuntime>,
        owner: String,
    }

    impl Slot {
        fn reserve(runtime: &Arc<McpRouteRuntime>, owner: &str) -> Option<Self> {
            let mut in_flight = lock(&runtime.tool_tasks.in_flight);
            let count = in_flight.entry(owner.to_owned()).or_default();
            if *count >= MAX_TOOL_TASKS_PER_OWNER {
                return None;
            }
            *count += 1;
            Some(Self {
                runtime: Arc::clone(runtime),
                owner: owner.to_owned(),
            })
        }
    }

    impl Drop for Slot {
        fn drop(&mut self) {
            let mut in_flight = lock(&self.runtime.tool_tasks.in_flight);
            if let Some(count) = in_flight.get_mut(&self.owner) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    in_flight.remove(&self.owner);
                }
            }
        }
    }

    /// The context a background run executes with: its own cancellation for
    /// both Code Mode (`ct`) and upstream calls (`LabRequestCancellation`), so
    /// neither is bound to the request that started it.
    pub(crate) fn run_context(
        context: &RequestContext<RoleServer>,
        cancel: &CancellationToken,
    ) -> RequestContext<RoleServer> {
        let mut run_context = context.clone();
        run_context.ct = cancel.clone();
        run_context
            .extensions
            .insert(LabRequestCancellation::detached(cancel.clone()));
        run_context
    }

    /// The run's next input request; pending forever when it has none.
    async fn next_ask(input: &mut Option<InlineInput>) -> InputAsk {
        if let Some(input) = input
            && let Some(ask) = input.asks.recv().await
        {
            return ask;
        }
        std::future::pending().await
    }

    /// Task lifetime: rmcp fixes it at creation and aborts the run when it
    /// passes, so a run that may wait for a person gets room for two waits.
    fn task_ttl_ms(input: Option<&InlineInput>) -> u64 {
        input.map_or(TOOL_TASK_TTL_MS, |input| {
            let wait = u64::try_from(input.wait.as_millis()).unwrap_or(u64::MAX);
            TOOL_TASK_TTL_MS.saturating_add(wait.saturating_mul(2))
        })
    }

    fn execution_id(result: &Outcome) -> Option<String> {
        result.as_ref().ok()?.structured_content.as_ref()?["execution_id"]
            .as_str()
            .map(str::to_owned)
    }

    impl LabMcpServer {
        /// The existing request-path authority checks, evaluated again now.
        async fn authority_still_current(&self, context: &RequestContext<RoleServer>) -> bool {
            self.route_team_credentials_current().await
                && !matches!(
                    crate::mcp::bound_access::project_execution_binding(
                        &context.extensions,
                        std::time::SystemTime::now(),
                    ),
                    crate::mcp::bound_access::ProjectExecutionBinding::Unavailable
                )
        }

        /// Poll `run` inline. If it finishes within `after`, return its result
        /// unchanged; otherwise move the same future into rmcp's TaskManager
        /// and return the handle. `cancel` must be the token the run honors.
        ///
        /// With `input`, a run that asks the caller for input is promoted at
        /// once and each ask is surfaced through `tasks/get` as
        /// `input_required`; if no task slot is free the run falls back to
        /// inline `input_required` results instead.
        pub(crate) async fn complete_or_promote_to_task<F>(
            &self,
            context: &RequestContext<RoleServer>,
            cancel: CancellationToken,
            after: Duration,
            run: F,
            mut input: Option<InlineInput>,
        ) -> Result<CallToolResponse, ErrorData>
        where
            F: Future<Output = Outcome> + Send + 'static,
        {
            // Dropping the run (handler drop, TTL abort, shutdown) cancels it.
            let cancel_on_drop = cancel.clone().drop_guard();
            // Task-locals do not cross into TaskManager's spawned task.
            let attribution = labby_runtime::usage_actor::attribution();
            let actor = labby_runtime::usage_actor::current();
            let mut run = Box::pin(async move {
                match attribution {
                    Some(attribution) => {
                        labby_runtime::usage_actor::scope_attributed(attribution, run).await
                    }
                    None => labby_runtime::usage_actor::scope(actor, run).await,
                }
            });
            // A task handle is only usable if a later request can prove it is the same
            // owner: without an AuthContext on stateless HTTP every request gets a new
            // relay session, so the owner changes. Those runs stay inline.
            let promotable = self.caller_can_resume(context);
            let mut first_ask = None;
            tokio::select! {
                result = &mut run => return result.map(Into::into),
                () = context.ct.cancelled() => {
                    cancel.cancel();
                    return run.await.map(Into::into);
                }
                () = tokio::time::sleep(after), if promotable => {}
                ask = next_ask(&mut input), if promotable => first_ask = Some(ask),
            }
            // The run keeps the authority captured at request time. Re-check the
            // route's Team credential and the project transport binding before
            // handing it a handle that outlives the request.
            if !self.authority_still_current(context).await {
                cancel.cancel();
                drop(run.await);
                tracing::warn!(
                    surface = "mcp",
                    service = "codemode",
                    action = "tool_task.denied",
                    kind = "forbidden",
                    "caller authority changed before promotion; run cancelled"
                );
                return Ok(crate::mcp::result_format::error_result_from_envelope(
                    crate::mcp::envelope::build_error(
                        "codemode",
                        "call_tool",
                        "forbidden",
                        "Gateway credential is unavailable",
                    ),
                )
                .into());
            }
            let owner = self.tool_task_owner(context);
            let Some(slot) = Slot::reserve(&self.route_runtime, &owner) else {
                tracing::info!(
                    surface = "mcp",
                    service = "codemode",
                    action = "tool_task.inline",
                    max_in_flight = MAX_TOOL_TASKS_PER_OWNER,
                    "tool task cap reached; run stays inline"
                );
                if let Some(mut input) = input {
                    // Answer prompts inline instead; the parked run owns its
                    // cancellation from here, so the drop guard stands down.
                    input.first = first_ask;
                    let cancel = cancel_on_drop.disarm();
                    let run: RunFuture = run;
                    return run_with_inline_input(&context.ct, cancel, run, input).await;
                }
                // Inline again, so the request's cancellation reaches the run as before promotion.
                return tokio::select! {
                    result = &mut run => result.map(Into::into),
                    () = context.ct.cancelled() => {
                        cancel.cancel();
                        run.await.map(Into::into)
                    }
                };
            };
            let evidence = (
                Arc::clone(&self.access_runtime),
                crate::dispatch::setup::client_evidence::binding_from_extensions(
                    &context.extensions,
                ),
            );
            let registry = &self.route_runtime.tool_tasks;
            let ttl_ms = task_ttl_ms(input.as_ref());
            let options = TaskOptions::new()
                .with_ttl_ms(ttl_ms)
                .with_poll_interval_ms(POLL_INTERVAL_MS);
            let span = tracing::Span::current();
            // Acquire before publishing the promoted owner. The operation
            // runs independently of the initiating tools/call request.
            let receipt = self
                .gateway_manager
                .as_ref()
                .map(|manager| manager.begin_code_mode_receipt_owner());
            let operation_ok = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let successful_operation = Arc::clone(&operation_ok);
            let mut task = registry.manager.spawn(options, move |task| {
                let task_id = format!("{TOOL_TASK_PREFIX}{}", task.task_id());
                Box::pin(
                    async move {
                        let _slot = slot;
                        let _cancel_on_drop = cancel_on_drop;
                        let started = Instant::now();
                        let mut input = input;
                        let mut serving = futures::stream::FuturesUnordered::new();
                        if let Some(ask) = first_ask {
                            serving.push(serve_ask_on_task(task.clone(), ask));
                        }
                        let outcome = loop {
                            tokio::select! {
                                result = std::panic::AssertUnwindSafe(&mut run).catch_unwind() => break result,
                                () = task.cancelled() => {
                                    cancel.cancel();
                                    drop(std::panic::AssertUnwindSafe(run).catch_unwind().await);
                                    tracing::info!(surface = "mcp", service = "codemode",
                                        action = "tool_task.cancelled", task_id,
                                        elapsed_ms = started.elapsed().as_millis(), "tool task cancelled");
                                    return Err(TaskExit::Cancelled);
                                }
                                ask = next_ask(&mut input) => {
                                    serving.push(serve_ask_on_task(task.clone(), ask));
                                }
                                Some(()) = serving.next(), if !serving.is_empty() => {}
                            }
                        };
                        let Ok(result) = outcome else {
                            tracing::error!(surface = "mcp", service = "codemode",
                                action = "tool_task.failed", task_id, kind = "panic",
                                elapsed_ms = started.elapsed().as_millis(), "tool task panicked");
                            return Err(TaskExit::Error(ErrorData::internal_error(
                                "Tool task failed",
                                None,
                            )));
                        };
                        let kind = match &result {
                            Ok(result) if result.is_error == Some(true) => "tool_error",
                            Ok(_) => "ok",
                            Err(_) => "protocol_error",
                        };
                        tracing::info!(surface = "mcp", service = "codemode",
                            action = "tool_task.completed", task_id, kind,
                            execution_id = execution_id(&result),
                            elapsed_ms = started.elapsed().as_millis(), "tool task finished");
                        if let Ok(result) = &result {
                            crate::dispatch::setup::client_evidence::record_completed_tool(
                                &evidence.0,
                                evidence.1,
                                &CallToolResponse::Complete(result.clone()),
                            )
                            .await;
                        }
                        // This witness is intentionally separate from the
                        // SDK's subsequent terminal publication.
                        if matches!(&result, Ok(result) if result.is_error != Some(true))
                            && !task.is_cancel_requested()
                        {
                            successful_operation.store(true, std::sync::atomic::Ordering::Release);
                        }
                        result.map_err(TaskExit::Error)
                    }
                    .instrument(span),
                )
            });
            if let Some(receipt) = receipt {
                registry.receipts.retain(
                    task.task_id.clone(),
                    receipt,
                    operation_ok,
                    Duration::from_millis(ttl_ms.saturating_mul(2)),
                );
            }
            {
                let mut owners = lock(&registry.owners);
                let now = Instant::now();
                owners.retain(|_, (_, until)| now < *until);
                let retain = Duration::from_millis(ttl_ms.saturating_mul(2));
                owners.insert(task.task_id.clone(), (owner.clone(), now + retain));
            }
            task.task_id = format!("{TOOL_TASK_PREFIX}{}", task.task_id);
            tracing::info!(
                surface = "mcp",
                service = "codemode",
                action = "tool_task.promoted",
                task_id = %task.task_id,
                owner = &owner[..owner.len().min(12)],
                "codemode run promoted to an MCP task"
            );
            Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
        }
    }
}
#[cfg(feature = "gateway")]
pub(crate) use promote::run_context;

impl LabMcpServer {
    /// Caller, credential and route identity a tool task is bound to: the same owner Code Mode
    /// history uses, so another credential of the same principal, subject, issuer, actor, or route
    /// authority (including a bound Team) cannot see it.
    #[cfg(feature = "gateway")]
    pub(crate) fn tool_task_owner(&self, context: &RequestContext<RoleServer>) -> String {
        self.code_mode_history_owner(context)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Whether a later request can prove it comes from the same owner, which
    /// a task handle or a parked Code Mode run needs: without an AuthContext
    /// on stateless HTTP every request gets a new relay session, so the owner
    /// changes from one request to the next.
    #[cfg(feature = "gateway")]
    pub(crate) fn caller_can_resume(&self, context: &RequestContext<RoleServer>) -> bool {
        crate::mcp::context::auth_context_from_extensions(&context.extensions).is_some()
            || self.transport_label != "http"
    }

    /// Without the gateway no tool task can be created, so nothing matches.
    #[cfg(not(feature = "gateway"))]
    fn tool_task_owner(&self, _context: &RequestContext<RoleServer>) -> String {
        String::new()
    }

    pub(crate) fn get_tool_task(
        &self,
        task_id: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        let detailed = self
            .route_runtime
            .tool_tasks
            .detailed(task_id, &self.tool_task_owner(context))?;
        #[cfg(feature = "gateway")]
        if let Some(id) = task_id.strip_prefix(TOOL_TASK_PREFIX) {
            self.route_runtime
                .tool_tasks
                .receipts
                .observe(id, detailed.task.status());
        }
        Ok(GetTaskResult::new(detailed))
    }

    pub(crate) fn cancel_tool_task(
        &self,
        task_id: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let registry = &self.route_runtime.tool_tasks;
        let detailed = registry.detailed(task_id, &self.tool_task_owner(context))?;
        if !matches!(
            detailed.task.status,
            TaskStatus::Working | TaskStatus::InputRequired
        ) {
            return Err(ErrorData::invalid_params("task already terminal", None));
        }
        let id = &task_id[TOOL_TASK_PREFIX.len()..];
        #[cfg(feature = "gateway")]
        registry.receipts.cancel_requested(id);
        registry.manager.cancel_task(id).map_err(|_| not_found())
    }

    /// Deliver the caller's answers to input requests a Code Mode tool task
    /// forwarded from an upstream server. Unknown or already answered keys
    /// are ignored, as the Tasks extension requires.
    pub(crate) fn update_tool_task(
        &self,
        task_id: &str,
        input_responses: rmcp::model::InputResponses,
        context: &RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let registry = &self.route_runtime.tool_tasks;
        let id = registry.owned(task_id, &self.tool_task_owner(context))?;
        registry
            .manager
            .update_task(&id, input_responses)
            .map_err(|_| not_found())
    }
}

#[cfg(all(test, feature = "gateway"))]
#[path = "tool_tasks_tests.rs"]
mod tests;
