//! What a caller gets for a handle whose Code Mode run is no longer here.
//!
//! The run itself lives in one process. Its record in
//! [`labby_gateway::codemode_runs`] outlives that process, so a handle from
//! before a restart still leads to the final result, or to a report of what
//! ended and what is uncertain. Labby never runs the script or one of its
//! calls again: only the caller can know whether that is safe.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use labby_codemode::recorder::CallEnd;
use labby_codemode::{
    CodeModeCallError, CodeModeErrorOrigin, CodeModeRecoveryAction, CodeModeRecoveryAdvice,
    CodeModeSameArgumentsRetry, CodeModeSideEffectRisk, ToolScope,
};
use labby_gateway::codemode_runs::{
    RunOutcome, RunRecorder, StoredCall, StoredCallState, StoredRun, StoredRunState,
};
use labby_gateway::gateway::manager::GatewayManager;
use labby_gateway::upstream::pool::LeftTask;
use labby_runtime::agent_error::AgentErrorContext;
use rmcp::model::{
    CallToolResponse, CallToolResult, DetailedTask, JsonObject, Task, TaskPayload, TaskStatus,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use serde_json::{Value, json};

use crate::mcp::envelope::build_error_with_context;
use crate::mcp::result_format::error_result_from_envelope;
use crate::mcp::server::LabMcpServer;
use crate::mcp::tool_tasks::POLL_INTERVAL_MS;

/// Error kind of a run that was stopped from outside.
const INTERRUPTED: &str = "run_interrupted";
/// Rows kept of each list when the report would not fit otherwise.
const SHORT_LIST: usize = 20;

/// Request-extension marker carrying the run's recorder into
/// `call_tool_codemode_impl`.
#[derive(Clone)]
pub(crate) struct CodeModeRecordHandle(pub(crate) Arc<RunRecorder>);

/// How `result` is kept.
pub(crate) fn run_outcome(result: &Result<CallToolResult, ErrorData>) -> RunOutcome {
    match result {
        Ok(result) => RunOutcome::Result(json!(result)),
        Err(error) => RunOutcome::Error(json!(error)),
    }
}

/// A stored run, with what connected servers say about tasks it left.
pub(crate) struct Recovered {
    run: StoredRun,
    left: HashMap<u64, LeftTask>,
    /// Interceptors cover answers now, and none of them saw this report.
    withhold_results: bool,
}

impl Recovered {
    pub(crate) fn state(&self) -> &StoredRunState {
        &self.run.state
    }

    /// Whether the caller told the server of call `seq` to stop.
    fn was_cancelled(&self, seq: u64) -> bool {
        self.run
            .calls
            .iter()
            .any(|call| call.seq == seq && call.error_kind.as_deref() == Some(CANCELLED))
    }

    /// Whether a connected server still works on a call of the stopped run,
    /// so that waiting makes the report more certain.
    fn servers_still_work(&self) -> bool {
        self.run.state == StoredRunState::Interrupted
            && self
                .left
                .values()
                .any(|left| matches!(left, LeftTask::Working(_)))
    }

    /// How long the caller waits before it asks again. Each time Labby asks the
    /// servers that still work, so the slowest of them decides.
    fn poll_interval_ms(&self) -> u64 {
        let servers = self.left.values().filter_map(|left| match left {
            LeftTask::Working(poll) => u64::try_from(poll.as_millis()).ok(),
            _ => None,
        });
        servers.max().unwrap_or(0).max(POLL_INTERVAL_MS)
    }

    /// The run as the MCP task `task_id`.
    pub(crate) fn into_task(self, task_id: &str, max_bytes: usize) -> DetailedTask {
        let time = |ms| {
            jiff::Timestamp::from_millisecond(ms)
                .unwrap_or_default()
                .to_string()
        };
        let mut task = Task::new(
            task_id,
            TaskStatus::Working,
            time(self.run.created_ms),
            time(self.run.updated_ms),
        )
        .with_poll_interval_ms(self.poll_interval_ms());
        task.ttl_ms = self
            .run
            .expires_ms
            .and_then(|end| u64::try_from(end - self.run.created_ms).ok());
        if self.servers_still_work() {
            let ended = self
                .run
                .calls
                .iter()
                .filter(|call| is_settled(call.state))
                .count();
            task.status_message = Some(format!(
                "This run was stopped. A connected server still works on one of its calls; {ended} \
                 of {} calls ended. Cancel the task to stop that server too.",
                self.run.calls.len()
            ));
            return DetailedTask::new(task, TaskPayload::Working);
        }
        let payload = match &self.run.state {
            StoredRunState::Working { .. } => TaskPayload::Working,
            StoredRunState::Cancelled => TaskPayload::Cancelled,
            StoredRunState::Failed(error) => TaskPayload::Failed {
                error: object(error.clone()),
            },
            StoredRunState::Finished(Some(result)) => TaskPayload::Completed {
                result: object(result.clone()),
            },
            StoredRunState::Finished(None) => TaskPayload::Completed {
                result: object(json!(too_large())),
            },
            StoredRunState::Interrupted => TaskPayload::Completed {
                result: object(json!(self.report(max_bytes))),
            },
        };
        DetailedTask::new(task, payload)
    }

    /// The run as the answer to a call that brings a person's answer.
    pub(crate) fn into_response(self, max_bytes: usize) -> Result<CallToolResponse, ErrorData> {
        match &self.run.state {
            StoredRunState::Finished(Some(result)) => {
                serde_json::from_value::<CallToolResult>(result.clone())
                    .map(Into::into)
                    .map_err(|_| ErrorData::internal_error("stored result is unreadable", None))
            }
            StoredRunState::Finished(None) => Ok(too_large().into()),
            StoredRunState::Failed(error) => Err(serde_json::from_value(error.clone())
                .unwrap_or_else(|_| ErrorData::internal_error("the run failed", None))),
            StoredRunState::Cancelled => Err(ErrorData::invalid_request(
                "the Code Mode run that asked was cancelled",
                None,
            )),
            StoredRunState::Working { .. } => Err(ErrorData::invalid_request(
                "the Code Mode run that asked still goes on and has this answer already, or runs \
                 in another Labby process; running the script again would repeat its calls",
                None,
            )),
            StoredRunState::Interrupted => Ok(self.report(max_bytes).into()),
        }
    }

    /// What ended, what is uncertain and what nobody answered.
    fn report(&self, max_bytes: usize) -> CallToolResult {
        let mut lists = Lists::default();
        for call in &self.run.calls {
            match call.state {
                state if is_settled(state) => lists.finished.push(call),
                // A server that took the call as a task may have worked on it
                // before its question, and may go on without the answer.
                StoredCallState::Waiting if call.task.is_none() => lists.unanswered.push(call),
                _ if call.read_only => lists.unread.push(call),
                _ => lists.uncertain.push(call),
            }
        }
        let advice = Advice::of(&self.run);
        // The result holds the envelope twice: as text and as structured content.
        let limit = max_bytes / 2;
        let mut report = [
            Detail::Full,
            Detail::NoResults,
            Detail::Counts,
            Detail::Short,
        ]
        .into_iter()
        .skip(usize::from(self.withhold_results))
        .map(|detail| advice.envelope(&self.run, &lists, detail))
        .find(|envelope| envelope.to_string().len() <= limit)
        .map_or_else(
            || error_result_from_envelope(advice.envelope(&self.run, &lists, Detail::Minimal)),
            error_result_from_envelope,
        );
        crate::mcp::labels::label_kept_report(&mut report.meta);
        report
    }
}

/// Error kind of a call that was cancelled.
const CANCELLED: &str = "cancelled";

/// Whether it is known how the call ended.
fn is_settled(state: StoredCallState) -> bool {
    matches!(
        state,
        StoredCallState::Ok | StoredCallState::Failed | StoredCallState::Refused
    )
}

#[derive(Default)]
struct Lists<'a> {
    finished: Vec<&'a StoredCall>,
    uncertain: Vec<&'a StoredCall>,
    unanswered: Vec<&'a StoredCall>,
    /// Calls that only read and had no answer yet.
    unread: Vec<&'a StoredCall>,
}

/// How much of a report is left when it must be smaller.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Detail {
    Full,
    /// Without the answers of finished calls.
    NoResults,
    /// Finished calls only as a count for each tool.
    Counts,
    /// The first rows of each list, without arguments.
    Short,
    /// Only how many calls each list has.
    Minimal,
}

fn row(call: &StoredCall, detail: Detail) -> Value {
    let parsed = |text: &Option<String>| {
        text.as_ref()
            .map(|text| serde_json::from_str(text).unwrap_or_else(|_| json!(text)))
    };
    let mut row = JsonObject::new();
    row.insert("tool".into(), json!(call.tool));
    if detail < Detail::Short
        && let Some(params) = parsed(&call.params)
    {
        row.insert("params".into(), params);
    }
    if is_settled(call.state) {
        row.insert("ok".into(), json!(call.state == StoredCallState::Ok));
    }
    if call.state == StoredCallState::Refused {
        row.insert("changed_nothing".into(), json!(true));
    }
    if let Some(kind) = &call.error_kind {
        row.insert("error_kind".into(), json!(kind));
    }
    if detail < Detail::NoResults
        && let Some(result) = parsed(&call.result)
    {
        row.insert("result".into(), result);
    }
    if let Some(artifact) = &call.artifact {
        row.insert("artifact_id".into(), json!(artifact));
    }
    if call.task.is_some() && !is_settled(call.state) {
        row.insert("server_task".into(), json!(true));
        if call.state == StoredCallState::Waiting {
            row.insert("asked_a_question".into(), json!(true));
        }
    }
    Value::Object(row)
}

/// What to do after a stopped run.
struct Advice {
    message: String,
    recovery: CodeModeRecoveryAdvice,
    side_effects: CodeModeSideEffectRisk,
}

impl Advice {
    fn of(run: &StoredRun) -> Self {
        let wrote = run
            .calls
            .iter()
            .any(|call| !call.read_only && call.state != StoredCallState::Refused);
        let stopped = "This Code Mode run was stopped before it ended: Labby restarted, or the \
                       run's time was up. Labby did not run it again.";
        if run.read_only || !wrote {
            return Self {
                message: format!("{stopped} It made no call that could change anything."),
                recovery: CodeModeRecoveryAdvice {
                    action: CodeModeRecoveryAction::RetryLater,
                    same_arguments: CodeModeSameArgumentsRetry::Safe,
                    guidance: "Run the same script again.".to_owned(),
                    retry_after_ms: None,
                },
                side_effects: CodeModeSideEffectRisk::NoneExpected,
            };
        }
        Self {
            message: format!(
                "{stopped} Calls in `finished_calls` ended and may have changed things. Calls in \
                 `uncertain_calls` were sent and have no known outcome."
            ),
            recovery: CodeModeRecoveryAdvice {
                action: CodeModeRecoveryAction::InspectAndEscalate,
                same_arguments: CodeModeSameArgumentsRetry::Discouraged,
                guidance: "Do not run the whole script again: it would repeat finished calls. \
                           Check each uncertain call at its server with a tool that reads, then \
                           run a new script that does only what is missing. A question in \
                           `unanswered_calls` is asked again when its tool is called again."
                    .to_owned(),
                retry_after_ms: None,
            },
            side_effects: CodeModeSideEffectRisk::Possible,
        }
    }

    fn envelope(&self, run: &StoredRun, lists: &Lists<'_>, detail: Detail) -> Value {
        let mut report = json!({
            "execution_id": run.execution_id,
        });
        for (name, calls) in [
            ("finished_calls", &lists.finished),
            ("uncertain_calls", &lists.uncertain),
            ("unanswered_calls", &lists.unanswered),
            ("unfinished_reads", &lists.unread),
        ] {
            let counted =
                detail == Detail::Minimal || detail >= Detail::Counts && name == "finished_calls";
            if counted {
                report[format!("{name}_count")] = json!(calls.len());
                if detail < Detail::Minimal {
                    let mut tools = BTreeMap::<&str, usize>::new();
                    for call in calls {
                        *tools.entry(&call.tool).or_default() += 1;
                    }
                    report[format!("{name}_by_tool")] =
                        tools.into_iter().take(SHORT_LIST).collect();
                }
                continue;
            }
            let shown = if detail == Detail::Short {
                SHORT_LIST
            } else {
                calls.len()
            };
            report[name] = calls
                .iter()
                .take(shown)
                .map(|call| row(call, detail))
                .collect();
            if calls.len() > shown {
                report[format!("{name}_count")] = json!(calls.len());
            }
        }
        let mut context = AgentErrorContext::for_service_action("codemode", "call_tool");
        context.origin = Some(CodeModeErrorOrigin::CodeMode);
        context.recovery = Some(self.recovery.clone());
        context.side_effects = Some(self.side_effects);
        build_error_with_context(
            "codemode",
            "call_tool",
            INTERRUPTED,
            &self.message,
            Some(&json!({ "run": report })),
            &context,
        )
    }
}

fn too_large() -> CallToolResult {
    let error = CodeModeCallError::new(
        "result_too_large",
        "This Code Mode run finished, but its result was too large to keep past a restart. Its \
         calls took effect. Artifacts it saved are still there: see codemode.listArtifacts().",
    );
    error_result_from_envelope(crate::mcp::result_format::code_mode_error_envelope(
        "codemode",
        "call_tool",
        &error,
    ))
}

fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(object) => object,
        _ => JsonObject::new(),
    }
}

impl LabMcpServer {
    /// Recorder for a run of this caller. Only a signed-in caller can prove
    /// after a restart that the run was theirs.
    pub(crate) fn run_recorder(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Option<Arc<RunRecorder>> {
        crate::mcp::context::auth_context_from_extensions(&context.extensions)?;
        let store = self.gateway_manager.as_ref()?.code_mode_runs()?;
        Some(store.recorder(&self.tool_task_owner(context)))
    }

    /// The kept run behind `handle`, if this caller started it.
    pub(crate) async fn recovered_run(
        &self,
        handle: &str,
        binding: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<Option<Recovered>, ErrorData> {
        let Some(manager) = &self.gateway_manager else {
            return Ok(None);
        };
        let Some(store) = manager.code_mode_runs() else {
            return Ok(None);
        };
        if crate::mcp::context::auth_context_from_extensions(&context.extensions).is_none() {
            return Ok(None);
        }
        let found = store
            .find(handle, binding, &self.tool_task_owner(context))
            .await
            .map_err(|error| {
                tracing::error!(
                    surface = "mcp",
                    service = "codemode",
                    action = "codemode.record.read",
                    kind = error.kind(),
                    error = %error,
                    "could not read the record of a Code Mode run"
                );
                ErrorData::internal_error("the record of this run cannot be read right now", None)
            })?;
        let Some(run) = found else {
            return Ok(None);
        };
        let mut recovered = Recovered {
            run,
            left: HashMap::new(),
            withhold_results: manager.interceptors_active().await,
        };
        if recovered.run.state == StoredRunState::Interrupted {
            self.ask_about_left_tasks(&mut recovered, context).await;
        }
        Ok(Some(recovered))
    }

    /// Stop the server tasks that keep a stopped run `working`. `false` when
    /// there are none; an error when a server could not be told.
    pub(crate) async fn cancel_left_tasks(
        &self,
        recovered: &Recovered,
        context: &RequestContext<RoleServer>,
    ) -> Result<bool, ErrorData> {
        let Some(manager) = self
            .gateway_manager
            .as_ref()
            .filter(|_| recovered.servers_still_work())
        else {
            return Ok(false);
        };
        let owner = self.request_runtime_owner(context);
        let (caller, _, _guard) = self
            .mcp_code_mode_caller(context, true, ToolScope::default())
            .await;
        let working = recovered
            .run
            .calls
            .iter()
            .filter(|call| matches!(recovered.left.get(&call.seq), Some(LeftTask::Working(_))))
            .filter_map(|call| Some((call.seq, call.task.as_ref()?)));
        let told = futures::future::join_all(working.map(async |(seq, (upstream, id))| {
            if !manager
                .cancel_left_code_mode_task(upstream, id, &owner, &caller)
                .await
            {
                return false;
            }
            // A server need not obey, so the report no longer waits for it.
            let end = CallEnd::Failed {
                kind: CANCELLED.to_owned(),
                no_effects: false,
                answered: false,
            };
            keep_end(manager, &recovered.run.run_id, seq, end).await;
            true
        }))
        .await;
        if told.contains(&false) {
            return Err(ErrorData::internal_error(
                "a connected server could not be told to stop; cancel again later",
                None,
            ));
        }
        Ok(true)
    }

    /// Ask connected servers about tasks that a stopped run left with them,
    /// and keep what they say.
    async fn ask_about_left_tasks(
        &self,
        recovered: &mut Recovered,
        context: &RequestContext<RoleServer>,
    ) {
        let open: Vec<(u64, String, String)> = recovered
            .run
            .calls
            .iter()
            .filter(|call| !is_settled(call.state))
            .filter_map(|call| {
                let (upstream, id) = call.task.clone()?;
                self.route_scope
                    .allows_upstream(&upstream)
                    .then_some((call.seq, upstream, id))
            })
            .collect();
        let Some(manager) = &self.gateway_manager else {
            return;
        };
        if open.is_empty() || !self.authority_still_current(context).await {
            return;
        }
        let owner = self.request_runtime_owner(context);
        let (caller, _, _guard) = self
            .mcp_code_mode_caller(context, true, ToolScope::default())
            .await;
        let answers = futures::future::join_all(open.into_iter().map(|(seq, upstream, id)| {
            let (owner, caller) = (&owner, &caller);
            async move {
                let left = manager
                    .left_code_mode_task(&upstream, &id, owner, caller)
                    .await;
                (seq, left)
            }
        }))
        .await;
        for (seq, left) in answers {
            match left {
                Some(LeftTask::Ended(end)) => {
                    keep_end(manager, &recovered.run.run_id, seq, end.clone()).await;
                    settle(&mut recovered.run, seq, end);
                }
                Some(LeftTask::Working(_)) if recovered.was_cancelled(seq) => {}
                Some(left) => {
                    recovered.left.insert(seq, left);
                }
                None => {}
            }
        }
    }
}

async fn keep_end(manager: &GatewayManager, run_id: &str, seq: u64, end: CallEnd) {
    if let Some(store) = manager.code_mode_runs()
        && let Err(error) = store.settle_call(run_id, seq, end).await
    {
        tracing::warn!(
            surface = "mcp",
            service = "codemode",
            action = "codemode.record.settle",
            kind = error.kind(),
            error = %error,
            "could not keep what became of a server task"
        );
    }
}

fn settle(run: &mut StoredRun, seq: u64, end: CallEnd) {
    let Some(call) = run.calls.iter_mut().find(|call| call.seq == seq) else {
        return;
    };
    call.state = StoredCallState::of(&end);
    match end {
        CallEnd::Ok { result, artifact } => {
            call.error_kind = None;
            call.result = result;
            call.artifact = artifact;
        }
        CallEnd::Failed { kind, .. } => call.error_kind = Some(kind),
    }
}

#[cfg(test)]
#[path = "codemode_record_tests.rs"]
mod tests;
