//! Tell the MCP caller what a Code Mode run is doing while it waits.
//!
//! The run keeps its state in a [`RunProgress`]; this module reads it at a
//! fixed pace. Nothing is queued, so a busy run cannot flood its caller.
//!
//! - While the `tools/call` is open, a caller that sent a `progressToken`
//!   gets `notifications/progress`. Over HTTP the first one turns the answer
//!   from plain JSON into an event stream, which is why a run that ends
//!   within [`FIRST_AFTER`] sends none.
//! - Once the run is a task, the call is answered and its stream is closed,
//!   so the same text goes into the task's `statusMessage`
//!   (see `tool_tasks.rs`).

use std::time::Duration;

use futures::future::BoxFuture;
use labby_codemode::RunProgress;
use rmcp::model::{CallToolResponse, ProgressNotificationParam, ProgressToken};
use rmcp::service::{Peer, RequestContext, ServiceError};
use rmcp::{ErrorData, RoleServer};
use tokio::time::Instant;

/// A shorter run answers without any progress, in plain JSON.
const FIRST_AFTER: Duration = Duration::from_secs(1);
/// How often the run's state is read, and the closest two reports can be.
pub(crate) const TICK: Duration = Duration::from_millis(500);
/// A run with no news is reported again after this long, so that the caller
/// and anything between can tell it from a dead connection.
const HEARTBEAT: Duration = Duration::from_secs(10);
/// How long a finished run waits for a report that is already being sent, so
/// that the report does not arrive after the answer.
const LAST_REPORT_GRACE: Duration = Duration::from_millis(250);

/// Request-extension marker carrying the run's progress.
#[derive(Clone)]
struct ProgressHandle(RunProgress);

/// The progress of the run that `context` belongs to.
pub(crate) fn of(context: &RequestContext<RoleServer>) -> RunProgress {
    context
        .extensions
        .get::<ProgressHandle>()
        .map(|handle| handle.0.clone())
        .unwrap_or_default()
}

/// Poll `run` to its end, reporting `progress` to the caller meanwhile.
/// Without a `token` the caller asked for no progress and gets none.
async fn report_while<T>(
    peer: &Peer<RoleServer>,
    token: Option<ProgressToken>,
    progress: &RunProgress,
    run: impl Future<Output = T>,
) -> T {
    let Some(token) = token else {
        return run.await;
    };
    tokio::pin!(run);
    let started = Instant::now();
    let mut sending: Option<BoxFuture<'_, Result<(), ServiceError>>> = None;
    let mut next_look = started + FIRST_AFTER;
    let mut last: Option<(String, Instant)> = None;
    let mut reachable = true;
    loop {
        tokio::select! {
            biased;
            output = &mut run => {
                if let Some(sending) = sending {
                    drop(tokio::time::timeout(LAST_REPORT_GRACE, sending).await);
                }
                return output;
            }
            sent = async { sending.as_mut().expect("guarded").await }, if sending.is_some() => {
                sending = None;
                next_look = Instant::now() + TICK;
                if let Err(error) = sent {
                    // The run goes on; its answer fails or succeeds by itself.
                    reachable = false;
                    tracing::debug!(
                        surface = "mcp",
                        service = "codemode",
                        action = "codemode.progress",
                        error = %error,
                        "stopped reporting Code Mode progress to the caller"
                    );
                }
            }
            () = tokio::time::sleep_until(next_look), if sending.is_none() && reachable => {
                let now = Instant::now();
                next_look = now + TICK;
                let status = progress.status();
                let news = last
                    .as_ref()
                    .is_none_or(|(text, at)| *text != status || now >= *at + HEARTBEAT);
                if news {
                    // Seconds since the start: it must grow with every report,
                    // and a script's total amount of work is unknown.
                    let seconds = (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
                    let report = ProgressNotificationParam::new(token.clone(), seconds)
                        .with_message(status.clone());
                    last = Some((status, now));
                    sending = Some(Box::pin(peer.notify_progress(report)));
                }
            }
        }
    }
}

/// Answer a `codemode` call with `respond`, telling the caller meanwhile what
/// the run is doing.
pub(crate) async fn reporting<F>(
    mut context: RequestContext<RoleServer>,
    respond: impl FnOnce(RequestContext<RoleServer>) -> F,
) -> Result<CallToolResponse, ErrorData>
where
    F: Future<Output = Result<CallToolResponse, ErrorData>>,
{
    let progress = RunProgress::default();
    context.extensions.insert(ProgressHandle(progress.clone()));
    let peer = context.peer.clone();
    let token = context.meta.get_progress_token();
    report_while(&peer, token, &progress, respond(context)).await
}

#[cfg(test)]
#[path = "codemode_progress_tests.rs"]
mod tests;
