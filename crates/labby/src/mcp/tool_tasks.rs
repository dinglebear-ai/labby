//! MCP Task handles for long-running Labby tool calls (Code Mode).
//!
//! A tasks-negotiated `codemode` call that outlives [`CODEMODE_TASK_AFTER`] is
//! returned as a `CreateTaskResult`; the run keeps going in this process and
//! its result is read with `tasks/get`. Handles are in memory only, owned by
//! the creating caller and route, and expire with the native task TTL.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{
    CallToolResponse, CallToolResult, CreateTaskResult, DetailedTask, GetTaskResult, Task,
    TaskPayload, TaskStatus,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::mcp::native_tasks::{POLL_INTERVAL_MS, TASK_TTL_MS};
use crate::mcp::server::LabMcpServer;

pub(crate) const TOOL_TASK_PREFIX: &str = "labby:tooltask:";
/// A Code Mode run still going after this long becomes an MCP Task.
pub(crate) const CODEMODE_TASK_AFTER: Duration = Duration::from_secs(2);

type Outcome = Result<CallToolResult, ErrorData>;

struct State {
    outcome: Option<Outcome>,
    cancelled: bool,
    updated_ms: u64,
}

struct Entry {
    owner: String,
    created_ms: u64,
    cancel: CancellationToken,
    state: Arc<Mutex<State>>,
}

/// Running and recently finished tool-call tasks for one MCP route.
#[derive(Default)]
pub(crate) struct ToolTaskRegistry {
    entries: Mutex<HashMap<String, Entry>>,
}

fn now_ms() -> u64 {
    labby_runtime::agent_runtime::system_now_millis()
}

fn not_found() -> ErrorData {
    ErrorData::invalid_params("task not found", None)
}

fn timestamp(millis: u64) -> String {
    i64::try_from(millis)
        .ok()
        .and_then(|millis| jiff::Timestamp::from_millisecond(millis).ok())
        .map(|value| value.to_string())
        .unwrap_or_default()
}

fn to_object<T: serde::Serialize>(
    value: &T,
) -> Result<serde_json::Map<String, serde_json::Value>, ErrorData> {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .ok_or_else(|| ErrorData::internal_error("Task result unavailable", None))
}

fn joined(result: Result<Outcome, tokio::task::JoinError>) -> Outcome {
    result.unwrap_or_else(|_| Err(ErrorData::internal_error("Tool task failed", None)))
}

impl ToolTaskRegistry {
    fn lookup<R>(
        &self,
        task_id: &str,
        owner: &str,
        read: impl FnOnce(&Entry) -> R,
    ) -> Result<R, ErrorData> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries
            .get(task_id)
            .filter(|entry| entry.owner == owner)
            .filter(|entry| now_ms().saturating_sub(entry.created_ms) < TASK_TTL_MS)
            .map(read)
            .ok_or_else(not_found)
    }
}

impl LabMcpServer {
    /// Caller and route identity a tool task is bound to. Another subject,
    /// issuer, actor, or route authority (including a bound Team) cannot see it.
    fn tool_task_owner(&self, context: &RequestContext<RoleServer>) -> String {
        let auth = crate::mcp::context::auth_context_from_extensions(&context.extensions);
        json!([
            self.route_scope.notification_authority_key(),
            auth.map(|auth| auth.issuer.as_str()),
            auth.map(|auth| auth.sub.as_str()),
            auth.and_then(|auth| auth.actor_key.as_deref()),
        ])
        .to_string()
    }

    /// Run `run` in the background. If it finishes within `after`, return its
    /// result unchanged; otherwise register it as a task and return the handle.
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
        let mut handle = tokio::spawn(run);
        tokio::select! {
            result = &mut handle => return joined(result).map(Into::into),
            () = context.ct.cancelled() => {
                cancel.cancel();
                return joined(handle.await).map(Into::into);
            }
            () = tokio::time::sleep(after) => {}
        }
        let created_ms = now_ms();
        let task_id = format!("{TOOL_TASK_PREFIX}{}", uuid::Uuid::new_v4());
        let state = Arc::new(Mutex::new(State {
            outcome: None,
            cancelled: false,
            updated_ms: created_ms,
        }));
        {
            let mut entries = self
                .route_runtime
                .tool_tasks
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            entries.retain(|_, entry| created_ms.saturating_sub(entry.created_ms) < TASK_TTL_MS);
            entries.insert(
                task_id.clone(),
                Entry {
                    owner: self.tool_task_owner(context),
                    created_ms,
                    cancel,
                    state: Arc::clone(&state),
                },
            );
        }
        tokio::spawn(async move {
            let outcome = joined(handle.await);
            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
            state.outcome = Some(outcome);
            state.updated_ms = now_ms();
        });
        let task = Task::new(
            task_id,
            TaskStatus::Working,
            timestamp(created_ms),
            timestamp(created_ms),
        )
        .with_ttl_ms(TASK_TTL_MS)
        .with_poll_interval_ms(POLL_INTERVAL_MS);
        Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
    }

    pub(crate) fn get_tool_task(
        &self,
        task_id: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        let owner = self.tool_task_owner(context);
        let (created_ms, state) =
            self.route_runtime
                .tool_tasks
                .lookup(task_id, &owner, |entry| {
                    (entry.created_ms, Arc::clone(&entry.state))
                })?;
        let state = state.lock().unwrap_or_else(|e| e.into_inner());
        let payload = match (&state.outcome, state.cancelled) {
            (_, true) => TaskPayload::Cancelled,
            (None, false) => TaskPayload::Working,
            (Some(Ok(result)), false) => TaskPayload::Completed {
                result: to_object(result)?,
            },
            (Some(Err(error)), false) => TaskPayload::Failed {
                error: to_object(error)?,
            },
        };
        let task = Task::new(
            task_id.to_owned(),
            TaskStatus::Working,
            timestamp(created_ms),
            timestamp(state.updated_ms),
        )
        .with_ttl_ms(TASK_TTL_MS)
        .with_poll_interval_ms(POLL_INTERVAL_MS);
        Ok(GetTaskResult::new(DetailedTask::new(task, payload)))
    }

    pub(crate) fn cancel_tool_task(
        &self,
        task_id: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let owner = self.tool_task_owner(context);
        let (cancel, state) = self
            .route_runtime
            .tool_tasks
            .lookup(task_id, &owner, |entry| {
                (entry.cancel.clone(), Arc::clone(&entry.state))
            })?;
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        if state.outcome.is_some() || state.cancelled {
            return Err(ErrorData::invalid_params("Task is already terminal", None));
        }
        state.cancelled = true;
        state.updated_ms = now_ms();
        cancel.cancel();
        Ok(())
    }

    pub(crate) fn update_tool_task(
        &self,
        task_id: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let owner = self.tool_task_owner(context);
        self.route_runtime
            .tool_tasks
            .lookup(task_id, &owner, |_| ())?;
        Err(ErrorData::invalid_params(
            "Native Agent Tasks have no outstanding input requests",
            None,
        ))
    }
}

#[cfg(test)]
#[path = "tool_tasks_tests.rs"]
mod tests;
