//! MCP Task handles for long-running Labby tool calls (Code Mode).
//!
//! A tasks-negotiated `codemode` call that outlives [`CODEMODE_TASK_AFTER`] is
//! returned as a `CreateTaskResult`; the run keeps going in this process and
//! its result is read with `tasks/get`. Handles are in memory only, owned by
//! the creating caller and route, and expire with the native task TTL.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;

use rmcp::model::{
    CallToolResponse, CallToolResult, CreateTaskResult, DetailedTask, GetTaskResult,
};
use rmcp::service::RequestContext;
use rmcp::task_manager::{TaskExit, TaskManager, TaskOptions};
use rmcp::{ErrorData, RoleServer};
use tokio_util::sync::CancellationToken;

use crate::mcp::native_tasks::{POLL_INTERVAL_MS, TASK_TTL_MS};
use crate::mcp::server::LabMcpServer;

pub(crate) const TOOL_TASK_PREFIX: &str = "labby:tooltask:";
/// A Code Mode run still going after this long becomes an MCP Task.
pub(crate) const CODEMODE_TASK_AFTER: Duration = Duration::from_secs(2);

type Outcome = Result<CallToolResult, ErrorData>;

/// rmcp's [`TaskManager`] owns status, results, TTL, and cancellation; this
/// adds only the caller binding Labby enforces on every task id.
#[derive(Default)]
pub(crate) struct ToolTaskRegistry {
    manager: TaskManager,
    owners: Mutex<HashMap<String, String>>,
}

fn not_found() -> ErrorData {
    ErrorData::invalid_params("task not found", None)
}

fn joined(result: Result<Outcome, tokio::task::JoinError>) -> Outcome {
    result.unwrap_or_else(|_| Err(ErrorData::internal_error("Tool task failed", None)))
}

impl ToolTaskRegistry {
    /// TaskManager id for a prefixed wire id the caller owns.
    fn owned(&self, task_id: &str, owner: &str) -> Result<String, ErrorData> {
        let id = task_id
            .strip_prefix(TOOL_TASK_PREFIX)
            .ok_or_else(not_found)?;
        let owners = self.owners.lock().unwrap_or_else(|e| e.into_inner());
        (owners.get(id).map(String::as_str) == Some(owner))
            .then(|| id.to_owned())
            .ok_or_else(not_found)
    }
}

fn prefixed(mut detailed: DetailedTask) -> DetailedTask {
    detailed.task.task_id = format!("{TOOL_TASK_PREFIX}{}", detailed.task.task_id);
    detailed
}

impl LabMcpServer {
    /// Caller, credential and route identity a tool task is bound to: the same owner Code Mode
    /// history uses, so another credential of the same principal, subject, issuer, actor, or route
    /// authority (including a bound Team) cannot see it.
    fn tool_task_owner(&self, context: &RequestContext<RoleServer>) -> String {
        self.code_mode_history_owner(context)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Run `run` in the background. If it finishes within `after`, return its
    /// result unchanged; otherwise hand it to the TaskManager and return the
    /// handle. TaskManager can only start work, not adopt a running future,
    /// so the registered task awaits the already-running run.
    /// `cancel` must be the token the run honors (not the request token).
    pub(crate) async fn complete_or_promote_to_task<F>(
        &self,
        context: &RequestContext<RoleServer>,
        cancel: CancellationToken,
        after: Duration,
        run: F,
    ) -> Result<CallToolResponse, ErrorData>
    where
        F: Future<Output = Outcome> + Send + 'static,
    {
        // Task-locals do not cross tokio::spawn; carry usage attribution in.
        let attribution = labby_runtime::usage_actor::attribution();
        let actor = labby_runtime::usage_actor::current();
        let mut handle = tokio::spawn(async move {
            match attribution {
                Some(attribution) => {
                    labby_runtime::usage_actor::scope_attributed(attribution, run).await
                }
                None => labby_runtime::usage_actor::scope(actor, run).await,
            }
        });
        // A task handle is only usable if a later request can prove it is the same owner:
        // without an AuthContext on stateless HTTP every request gets a new relay session,
        // so the owner changes and the handle could never be read. Those runs stay inline.
        let promotable = crate::mcp::context::auth_context_from_extensions(&context.extensions)
            .is_some()
            || self.transport_label != "http";
        tokio::select! {
            result = &mut handle => return joined(result).map(Into::into),
            () = context.ct.cancelled() => {
                cancel.cancel();
                return joined(handle.await).map(Into::into);
            }
            () = tokio::time::sleep(after), if promotable => {}
        }
        let registry = &self.route_runtime.tool_tasks;
        let options = TaskOptions::new()
            .with_ttl_ms(TASK_TTL_MS)
            .with_poll_interval_ms(POLL_INTERVAL_MS);
        let mut owners = registry.owners.lock().unwrap_or_else(|e| e.into_inner());
        owners.retain(|id, _| registry.manager.get_task(id).is_ok());
        let mut task = registry.manager.spawn(options, |task| {
            Box::pin(async move {
                tokio::select! {
                    result = &mut handle => joined(result).map_err(TaskExit::Error),
                    () = task.cancelled() => {
                        cancel.cancel();
                        drop(handle.await);
                        Err(TaskExit::Cancelled)
                    }
                }
            })
        });
        owners.insert(task.task_id.clone(), self.tool_task_owner(context));
        task.task_id = format!("{TOOL_TASK_PREFIX}{}", task.task_id);
        Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
    }

    pub(crate) fn get_tool_task(
        &self,
        task_id: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        let registry = &self.route_runtime.tool_tasks;
        let id = registry.owned(task_id, &self.tool_task_owner(context))?;
        let detailed = registry.manager.get_task(&id).map_err(|_| not_found())?;
        Ok(GetTaskResult::new(prefixed(detailed)))
    }

    pub(crate) fn cancel_tool_task(
        &self,
        task_id: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let registry = &self.route_runtime.tool_tasks;
        let id = registry.owned(task_id, &self.tool_task_owner(context))?;
        registry.manager.cancel_task(&id).map_err(|_| not_found())
    }

    pub(crate) fn update_tool_task(
        &self,
        task_id: &str,
        input_responses: impl IntoIterator<Item = (String, serde_json::Value)>,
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

#[cfg(test)]
#[path = "tool_tasks_tests.rs"]
mod tests;
