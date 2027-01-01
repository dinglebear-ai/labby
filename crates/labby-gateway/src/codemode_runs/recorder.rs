//! Record of one run: in memory until its caller gets a handle, on disk after.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use labby_codemode::recorder::{CallEnd, CodeModeRunRecorder, StartedCall};
use labby_runtime::error::ToolError;
use serde_json::Value;

use super::store::{CallChange, NewRun, RunStore, Written};

/// Longest a call, or a finished run, waits for its record to be on disk.
const WRITE_WAIT: Duration = Duration::from_secs(10);

/// How a run ended.
#[derive(Debug, Clone)]
pub enum RunOutcome {
    /// The MCP result of the call that started the run.
    Result(Value),
    /// The JSON-RPC error of that call.
    Error(Value),
    /// The caller cancelled the run.
    Cancelled,
}

#[derive(Default)]
struct State {
    execution_id: Option<String>,
    read_only: bool,
    /// Changes not on disk yet. `None` once the run is kept.
    buffered: Option<Vec<CallChange>>,
    /// The run ended before it was kept.
    outcome: Option<RunOutcome>,
    ended: bool,
    /// Calls whose server task could not be recorded.
    lost_tasks: HashSet<u64>,
}

/// Records one run. Nothing is written for a run that ends before
/// [`RunRecorder::keep`], which is most of them.
pub struct RunRecorder {
    store: Arc<RunStore>,
    run_id: String,
    owner: String,
    state: Mutex<State>,
}

impl RunRecorder {
    pub(super) fn new(store: Arc<RunStore>, owner: String) -> Self {
        Self {
            store,
            run_id: ulid::Ulid::new().to_string(),
            owner,
            state: Mutex::new(State {
                buffered: Some(Vec::new()),
                ..State::default()
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Name the execution and say whether it is confined to tools that only
    /// read. Called before the run makes its first call.
    pub fn describe(&self, execution_id: &str, read_only: bool) {
        let mut state = self.lock();
        state.execution_id = Some(execution_id.to_owned());
        state.read_only = read_only;
        if state.buffered.is_none() {
            drop(
                self.store
                    .describe(&self.run_id, execution_id.to_owned(), read_only),
            );
        }
    }

    /// Put the run on disk under `handle`, which its caller is about to get.
    /// A later handle of the same run leads to the same record. `binding` is
    /// what the caller must present beside the handle. When that fails, the
    /// run goes on, and its handle ends with this process.
    pub async fn keep(&self, handle: &str, binding: &str, ttl: Duration) {
        let written = {
            let mut state = self.lock();
            let new = state.buffered.take().map(|calls| NewRun {
                owner: self.owner.clone(),
                execution_id: state.execution_id.clone(),
                read_only: state.read_only,
                calls,
            });
            // Sent under the lock, so a call that starts now is written after.
            let kept = self.store.keep(&self.run_id, new, handle, binding, ttl);
            match state.outcome.take() {
                // Written in order, so this one confirms both.
                Some(outcome) => self.store.finish(&self.run_id, outcome),
                None => kept,
            }
        };
        confirm(written).await;
    }

    /// Store how the run ended. Returns when it is on disk, so the caller
    /// never sees a result that a restart could take back.
    pub async fn finish(&self, outcome: RunOutcome) {
        let written = {
            let mut state = self.lock();
            if std::mem::replace(&mut state.ended, true) {
                return;
            }
            if state.buffered.is_some() {
                state.outcome = Some(outcome);
                return;
            }
            self.store.finish(&self.run_id, outcome)
        };
        if !confirm(written).await {
            // Then at least say that it is over, when this is dropped.
            self.lock().ended = false;
        }
    }

    /// Record `change`; the write to wait for, when the run is on disk.
    fn change(&self, change: CallChange) -> Option<Written> {
        let mut state = self.lock();
        if let Some(buffered) = &mut state.buffered {
            buffered.push(change);
            return None;
        }
        Some(self.store.change(&self.run_id, change))
    }
}

/// Whether `written` is on disk, or need not be.
async fn is_safe(written: Option<Written>) -> bool {
    match written {
        Some(written) => confirm(written).await,
        None => true,
    }
}

/// Wait until `written` is on disk; `false` when it is not, or not in time.
async fn confirm(written: Written) -> bool {
    let error = match tokio::time::timeout(WRITE_WAIT, written).await {
        Ok(Ok(Ok(()))) => return true,
        Ok(Ok(Err(error))) => error.to_string(),
        Ok(Err(_)) => "the store has stopped".to_owned(),
        Err(_) => "the store did not answer in time".to_owned(),
    };
    tracing::error!(
        surface = "dispatch",
        service = "code_mode",
        action = "codemode.record",
        kind = "run_store_error",
        error = %error,
        "could not record what a Code Mode run does"
    );
    false
}

impl CodeModeRunRecorder for RunRecorder {
    fn call_started(&self, call: StartedCall) -> BoxFuture<'_, bool> {
        let read_only = call.read_only;
        let written = self.change(CallChange::Started(call));
        // Losing the record of a call that only reads misleads nobody.
        Box::pin(async move { read_only || is_safe(written).await })
    }

    fn call_waits(&self, seq: u64, waits: bool) -> BoxFuture<'_, bool> {
        // Without its task, a waiting call would look as if nothing had begun.
        if waits && self.lock().lost_tasks.contains(&seq) {
            return Box::pin(std::future::ready(true));
        }
        let written = self.change(CallChange::Waits { seq, waits });
        Box::pin(is_safe(written))
    }

    fn call_became_task(&self, seq: u64, upstream: String, task_id: String) -> BoxFuture<'_, ()> {
        let written = self.change(CallChange::BecameTask {
            seq,
            upstream,
            task_id,
        });
        Box::pin(async move {
            if !is_safe(written).await {
                self.lock().lost_tasks.insert(seq);
            }
        })
    }

    fn call_ended(&self, seq: u64, end: CallEnd) {
        drop(self.change(CallChange::Ended { seq, end }));
    }
}

impl Drop for RunRecorder {
    /// A kept run that is dropped was stopped from outside: its time was up,
    /// or this process is shutting down.
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        if !state.ended && state.buffered.is_none() {
            drop(self.store.interrupt(&self.run_id));
        }
    }
}

pub(super) fn store_error(message: impl std::fmt::Display) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "run_store_error".to_owned(),
        message: format!("Code Mode run store: {message}"),
    }
}
