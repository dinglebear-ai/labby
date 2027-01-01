//! Says when a long Code Mode run ends, however it ends.
//!
//! The run itself carries this, so a run that became a task, one that waits
//! for a person and one that answers its request directly are all covered. A
//! run that is dropped, as at the end of a task's lifetime, counts as stopped.

use std::sync::Arc;
use std::time::Instant;

use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};

use crate::dispatch::agent_events::{AgentEvents, FinishedRun, LONG_RUN, RunOutcome};
use crate::mcp::notice_identity::run_owner;
use crate::mcp::server::LabMcpServer;

pub(super) struct RunAlert {
    /// Taken when the run has ended. `None` when nobody can follow this run.
    owner: Option<(Arc<AgentEvents>, String)>,
    started: Instant,
}

impl RunAlert {
    pub(super) fn new(server: &LabMcpServer, context: &RequestContext<RoleServer>) -> Self {
        let owner = server
            .route_runtime
            .agent_events
            .clone()
            .and_then(|events| Some((events, run_owner(server, context)?)));
        Self {
            owner,
            started: Instant::now(),
        }
    }

    pub(super) fn ended(mut self, result: &Result<CallToolResult, ErrorData>, cancelled: bool) {
        let outcome = match result {
            _ if cancelled => RunOutcome::Cancelled,
            Ok(result) if result.is_error != Some(true) => RunOutcome::Succeeded,
            _ => RunOutcome::Failed,
        };
        let execution_id = result.as_ref().ok().and_then(|result| {
            result.structured_content.as_ref()?["execution_id"]
                .as_str()
                .map(str::to_owned)
        });
        self.announce(outcome, execution_id);
    }

    fn announce(&mut self, outcome: RunOutcome, execution_id: Option<String>) {
        let Some((events, actor)) = self.owner.take() else {
            return;
        };
        let elapsed = self.started.elapsed();
        if elapsed < LONG_RUN {
            return;
        }
        // The run's answer does not wait for this.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                events
                    .announce_run(FinishedRun {
                        actor,
                        outcome,
                        elapsed,
                        execution_id,
                    })
                    .await;
            });
        }
    }
}

impl Drop for RunAlert {
    fn drop(&mut self) {
        self.announce(RunOutcome::Cancelled, None);
    }
}

#[cfg(test)]
#[path = "run_alert_tests.rs"]
mod tests;
