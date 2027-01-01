//! Record of the calls of one run, written as they happen.
//!
//! A surface that hands a run to its caller before the run ends (an MCP task,
//! or a question the caller answers later) can lose the process in between.
//! It installs a [`CodeModeRunRecorder`], which is told of a call *before* the
//! host sends it and again when the host has an answer. What is left without
//! an answer is then what may or may not have happened.
//!
//! The kernel passes on only redacted, bounded text. The recorder decides what
//! it keeps and never decides whether a call may run.

use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Value;

use crate::runner_drive::PreparedOutcome;
use crate::{CodeModeCallError, CodeModeErrorOrigin, CodeModeSideEffectRisk};

/// Byte cap for the arguments kept of one call.
pub const RECORDED_PARAMS_BYTES: usize = 512;
/// Byte cap for the answer kept of one call.
pub const RECORDED_RESULT_BYTES: usize = 1024;

/// One call that is about to be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedCall {
    /// Runner sequence number, unique in the run and ascending.
    pub seq: u64,
    /// `<namespace>::<tool>`.
    pub tool: String,
    /// Redacted arguments as JSON text.
    pub params: Option<String>,
    /// Whether the catalog marks the tool as one that only reads. A connected
    /// server's own claim.
    pub read_only: bool,
}

/// How a call ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEnd {
    /// The tool answered.
    Ok {
        /// Redacted answer as JSON text, when it is small enough to keep.
        result: Option<String>,
        /// Where the run saved the whole answer.
        artifact: Option<String>,
    },
    /// The call failed.
    Failed {
        /// Stable error kind.
        kind: String,
        /// Whether it is known that the call changed nothing.
        no_effects: bool,
        /// Whether the tool itself answered with the failure.
        answered: bool,
    },
}

/// Keeps what a run did. Every method must return soon.
pub trait CodeModeRunRecorder: Send + Sync {
    /// Called before the call is sent. The call waits for the returned future,
    /// so a recorder that outlives the process can write first. `false` means
    /// that it could not, and then the call is not sent: a later report would
    /// say that it never happened.
    fn call_started(&self, call: StartedCall) -> BoxFuture<'_, bool>;
    /// The call waits for a person's answer (`true`) or is about to go on with
    /// it (`false`). When the latter cannot be recorded, which the returned
    /// `false` means, the answer is not used.
    fn call_waits(&self, seq: u64, waits: bool) -> BoxFuture<'_, bool>;
    /// The connected server `upstream` works on the call as its own task.
    fn call_became_task(&self, seq: u64, upstream: String, task_id: String) -> BoxFuture<'_, ()>;
    /// The call ended.
    fn call_ended(&self, seq: u64, end: CallEnd);
}

/// The call that the current task works on, for code below the kernel.
#[derive(Clone)]
pub struct RecordedCall {
    recorder: Arc<dyn CodeModeRunRecorder>,
    seq: u64,
}

tokio::task_local! {
    static CURRENT: RecordedCall;
}

impl RecordedCall {
    /// The call the current future belongs to, when its run is recorded.
    #[must_use]
    pub fn current() -> Option<Self> {
        CURRENT.try_with(Clone::clone).ok()
    }

    /// Say that the call waits for a person, or goes on.
    /// Whether that is recorded.
    pub async fn waits(&self, waits: bool) -> bool {
        self.recorder.call_waits(self.seq, waits).await
    }

    /// Say that `upstream` works on the call as its task `task_id`.
    pub async fn became_task(&self, upstream: &str, task_id: &str) {
        self.recorder
            .call_became_task(self.seq, upstream.to_owned(), task_id.to_owned())
            .await;
    }
}

/// A call that was not sent because nothing could be recorded about it.
pub(crate) fn not_recorded(tool: &str) -> CodeModeCallError {
    CodeModeCallError::new(
        "unavailable",
        "Labby could not record this call on disk, so it did not send it: after a restart nobody \
         could tell whether it happened. Check the disk that holds LABBY_HOME.",
    )
    .with_tool(tool)
    .with_side_effects(CodeModeSideEffectRisk::NoneExpected)
}

/// Record `started`, then run its call with [`RecordedCall::current`] set.
pub(crate) async fn start<T>(
    recorder: Arc<dyn CodeModeRunRecorder>,
    started: StartedCall,
    call: impl Future<Output = Result<T, CodeModeCallError>>,
) -> Result<T, CodeModeCallError> {
    let seq = started.seq;
    let tool = started.tool.clone();
    if !recorder.call_started(started).await {
        return Err(not_recorded(&tool));
    }
    CURRENT.scope(RecordedCall { recorder, seq }, call).await
}

/// How a finished call is recorded.
pub(crate) fn call_end(result: &Result<PreparedOutcome, CodeModeCallError>) -> CallEnd {
    match result {
        Ok(prepared) => CallEnd::Ok {
            result: recorded_text(&prepared.outcome.value, RECORDED_RESULT_BYTES),
            artifact: prepared
                .receipt
                .as_ref()
                .and_then(|receipt| receipt.artifact_id.clone()),
        },
        Err(error) => CallEnd::Failed {
            kind: error.kind.clone(),
            no_effects: error.side_effects == CodeModeSideEffectRisk::NoneExpected
                && !error.answered_by_server,
            answered: error.answered_by_server
                || error.origin == CodeModeErrorOrigin::ToolExecution,
        },
    }
}

/// JSON text of `value`, redacted; `None` when it is over `cap` bytes.
#[must_use]
pub fn recorded_text(value: &Value, cap: usize) -> Option<String> {
    crate::protocol::serialized_len_within(value, cap).ok()?;
    let redacted = labby_runtime::redact::redact_trace_value(value, cap);
    let text = labby_runtime::agent_error::redact_secret_like_segments(&redacted.to_string());
    (text.len() <= cap).then_some(text)
}

#[cfg(test)]
#[path = "recorder_tests.rs"]
mod tests;
