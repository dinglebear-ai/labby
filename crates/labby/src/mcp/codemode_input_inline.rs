//! Inline MRTR delivery of Code Mode input requests, for MCP clients that
//! answer `input_required` on `tools/call` but do not use tasks (Codex, or any
//! client when task promotion is unavailable).
//!
//! When a run asks for input, the `codemode` call returns `input_required`
//! with an opaque, unguessable `requestState`. The run keeps executing in a
//! background driver; other tool calls in the script continue while one waits.
//! The client's retry of the same call carries `inputResponses` plus that
//! state, which this module consumes exactly once: the retry delivers the
//! answers and waits for the run's next prompt or its final result. While the
//! person finishes something outside the app, such as a sign-in, that wait is
//! cut into rounds that carry a new state and no question.
//!
//! Parked runs live in process memory, bound to the creating owner, route and
//! exact call arguments, capped per owner and in total, and expire after the
//! input wait ceiling. A restart ends the run; its record then answers the
//! retry (see `codemode_record.rs`).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use labby_codemode::{
    CodeModeInputError, CodeModeInputRequests, CodeModeInputResponses, RunProgress,
};
use rmcp::ErrorData;
use rmcp::model::{CallToolResponse, CallToolResult, InputRequiredResult};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use labby_gateway::codemode_runs::RunRecorder;

use crate::mcp::codemode_input::{InputAsk, Outside, parse_requests};
use crate::mcp::codemode_record::run_outcome;
use crate::mcp::sign_in::WAIT as SIGN_IN_ROUND;

/// Prefix of every inline Code Mode `requestState`.
pub(crate) const STATE_PREFIX: &str = "cmin.";
/// Runs one owner may have parked at once; one more is cancelled. As many as an
/// owner may have as tasks, for the same reason.
const MAX_PARKED_PER_OWNER: usize = crate::mcp::tool_tasks::MAX_TOOL_TASKS_PER_OWNER;
/// Runs parked across the process.
const MAX_PARKED: usize = 64;
/// The same for runs that rest during a sign-in. Their clients call again at
/// once, and runs that wait for an answer must not take their room.
const MAX_RESTING_PER_OWNER: usize = 8;
const MAX_RESTING: usize = 64;
/// Window for gathering prompts raised by parallel calls into one round, so
/// fan-out does not spend the client's MRTR round budget one prompt at a time.
const BATCH_WINDOW: Duration = Duration::from_millis(50);
/// How often a run lets its client's request go while the person finishes
/// something outside the app. Clients stop after about ten rounds, so one round
/// later the run goes on without it, in a last request of its own.
const MAX_RESTS: u8 = 7;
/// The client calls again at once after such a round. One that does not has
/// gone, and its run stops.
const REST_TTL: Duration = Duration::from_mins(5);

pub(crate) type RunFuture =
    Pin<Box<dyn Future<Output = Result<CallToolResult, ErrorData>> + Send + 'static>>;

enum InlineEvent {
    Ask(CodeModeInputRequests),
    Done(Result<CallToolResult, ErrorData>),
}

struct ParkedRun {
    owner: String,
    binding: String,
    expires: Instant,
    ttl: Duration,
    events: mpsc::Receiver<InlineEvent>,
    answers: mpsc::Sender<CodeModeInputResponses>,
    cancel: CancellationToken,
    progress: RunProgress,
    /// Calls of the run whose person is finishing something outside the app.
    outside: Arc<Outside>,
    /// Requests let go while that went on, and whether this state is from one:
    /// it asked nothing, so there is no answer to hand on.
    rests: u8,
    resting: bool,
    record: Option<Arc<RunRecorder>>,
}

fn parked() -> &'static Mutex<HashMap<String, ParkedRun>> {
    static PARKED: OnceLock<Mutex<HashMap<String, ParkedRun>>> = OnceLock::new();
    PARKED.get_or_init(Default::default)
}

fn mint_state() -> Option<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(format!("{STATE_PREFIX}{}", hex::encode(bytes)))
}

/// Whether `state` was minted by this module.
pub(crate) fn is_inline_state(state: &str) -> bool {
    state.starts_with(STATE_PREFIX)
}

/// Outstanding asks from the run, each answered once all its keys are.
#[derive(Default)]
struct Outstanding {
    groups: Vec<(InputAsk, CodeModeInputResponses)>,
}

impl Outstanding {
    fn push(&mut self, ask: InputAsk) {
        self.groups.push((ask, CodeModeInputResponses::new()));
    }

    /// Requests still waiting for an answer, dropping asks the run gave up on.
    fn unanswered(&mut self) -> CodeModeInputRequests {
        self.groups.retain(|(ask, _)| !ask.reply.is_closed());
        let mut requests = CodeModeInputRequests::new();
        for (ask, answered) in &self.groups {
            for (key, request) in &ask.requests {
                if !answered.contains_key(key) {
                    requests.insert(key.clone(), request.clone());
                }
            }
        }
        requests
    }

    /// Route answers to their asks and reply to every ask now complete.
    fn deliver(&mut self, mut answers: CodeModeInputResponses) {
        for (ask, answered) in &mut self.groups {
            for key in ask.requests.keys() {
                if let Some(answer) = answers.remove(key) {
                    answered.insert(key.clone(), answer);
                }
            }
        }
        let (complete, open): (Vec<_>, Vec<_>) = std::mem::take(&mut self.groups)
            .into_iter()
            .partition(|(ask, answered)| ask.requests.len() == answered.len());
        self.groups = open;
        for (ask, answered) in complete {
            drop(ask.reply.send(Ok(answered)));
        }
    }
}

/// Collect asks that arrive within the batch window. The run keeps being
/// polled, since its parallel calls are what raise further asks; if it
/// finishes meanwhile, its result is returned.
async fn gather(
    run: &mut RunFuture,
    asks: &mut mpsc::Receiver<InputAsk>,
    outstanding: &mut Outstanding,
) -> Option<Result<CallToolResult, ErrorData>> {
    let window = tokio::time::sleep(BATCH_WINDOW);
    tokio::pin!(window);
    loop {
        tokio::select! {
            () = &mut window => return None,
            result = &mut *run => return Some(result),
            ask = asks.recv() => match ask {
                Some(ask) => outstanding.push(ask),
                None => return None,
            },
        }
    }
}

/// Keep the run's end, then hand it over.
async fn done(
    events: &mpsc::Sender<InlineEvent>,
    record: Option<&Arc<RunRecorder>>,
    result: Result<CallToolResult, ErrorData>,
) {
    if let Some(record) = record {
        record.finish(run_outcome(&result)).await;
    }
    drop(events.send(InlineEvent::Done(result)).await);
}

/// Background driver: keeps polling the run, surfaces prompts as events, and
/// routes the client's answers back to the waiting tool calls.
async fn drive(
    mut run: RunFuture,
    mut asks: mpsc::Receiver<InputAsk>,
    first: InputAsk,
    events: mpsc::Sender<InlineEvent>,
    mut answers: mpsc::Receiver<CodeModeInputResponses>,
    cancel: CancellationToken,
    wait: Duration,
    record: Option<Arc<RunRecorder>>,
) {
    let record = record.as_ref();
    let mut outstanding = Outstanding::default();
    outstanding.push(first);
    if let Some(result) = gather(&mut run, &mut asks, &mut outstanding).await {
        done(&events, record, result).await;
        return;
    }
    let mut awaiting_answers = false;
    let mut asks_open = true;
    // When the caller must have answered by: the parked state expires then,
    // so an unanswered prompt ends the run instead of leaving it (and its
    // runner) going with nobody able to resume it.
    let answer_deadline = tokio::time::sleep(wait);
    tokio::pin!(answer_deadline);
    loop {
        if !awaiting_answers {
            let requests = outstanding.unanswered();
            if !requests.is_empty() {
                if events.send(InlineEvent::Ask(requests)).await.is_err() {
                    return;
                }
                awaiting_answers = true;
                answer_deadline
                    .as_mut()
                    .reset(tokio::time::Instant::now() + wait);
            }
        }
        tokio::select! {
            result = &mut run => {
                done(&events, record, result).await;
                return;
            }
            ask = asks.recv(), if asks_open => match ask {
                Some(ask) => {
                    outstanding.push(ask);
                    if !awaiting_answers
                        && let Some(result) = gather(&mut run, &mut asks, &mut outstanding).await
                    {
                        done(&events, record, result).await;
                        return;
                    }
                }
                None => asks_open = false,
            },
            () = &mut answer_deadline, if awaiting_answers => {
                tracing::info!(
                    surface = "mcp",
                    service = "codemode",
                    action = "codemode.input.abandoned",
                    "nobody answered a parked Code Mode prompt in time; run cancelled"
                );
                cancel.cancel();
                for (ask, _) in std::mem::take(&mut outstanding.groups) {
                    drop(ask.reply.send(Err(CodeModeInputError::TimedOut)));
                }
                done(&events, record, run.await).await;
                return;
            }
            delivered = answers.recv() => match delivered {
                Some(delivered) => {
                    outstanding.deliver(delivered);
                    awaiting_answers = false;
                }
                // The parked entry is gone (expired, refused, or its request
                // dropped): nobody can answer, so the run stops.
                None => {
                    cancel.cancel();
                    for (ask, _) in std::mem::take(&mut outstanding.groups) {
                        drop(ask.reply.send(Err(CodeModeInputError::Cancelled)));
                    }
                    done(&events, record, run.await).await;
                    return;
                }
            },
        }
    }
}

pub(crate) fn expired_error() -> ErrorData {
    ErrorData::invalid_params(
        "the Code Mode run waiting for this answer has expired or already finished. Calls it had made may have taken effect, so check before you run the script again",
        None,
    )
}

/// Wait for the parked run's next event and turn it into the tool response.
async fn next_response(
    mut run: ParkedRun,
    request_cancel: &CancellationToken,
) -> Result<CallToolResponse, ErrorData> {
    run.outside.ended.store(false, Ordering::SeqCst);
    let event = loop {
        tokio::select! {
            biased;
            () = request_cancel.cancelled() => {
                run.cancel.cancel();
                return Err(ErrorData::internal_error("Code Mode request cancelled", None));
            }
            event = run.events.recv() => break event,
            () = tokio::time::sleep(SIGN_IN_ROUND), if !run.outside.over.is_cancelled() => {
                let waiting = run.outside.calls.load(Ordering::SeqCst) > 0;
                let ended = run.outside.ended.swap(false, Ordering::SeqCst);
                if !waiting && !ended {
                    continue;
                }
                if run.rests >= MAX_RESTS {
                    run.outside.over.cancel();
                }
                if let Some(state) = mint_state() {
                    run.rests += 1;
                    run.resting = true;
                    run.expires = Instant::now() + REST_TTL;
                    if let Some(record) = &run.record {
                        record.keep(&state, &run.binding, REST_TTL).await;
                    }
                    park(state.clone(), run)?;
                    tokio::spawn(stop_if_abandoned(state.clone()));
                    return Ok(InputRequiredResult::from_request_state(state).into());
                }
            }
        }
    };
    match event {
        Some(InlineEvent::Done(result)) => result.map(Into::into),
        None => Err(expired_error()),
        Some(InlineEvent::Ask(requests)) => {
            let input_requests = match parse_requests(&requests) {
                Ok(parsed) => parsed,
                Err(error) => {
                    // The caller cannot be shown this prompt; stop the run.
                    run.cancel.cancel();
                    return Err(ErrorData::invalid_request(error.to_string(), None));
                }
            };
            let Some(state) = mint_state() else {
                run.cancel.cancel();
                return Err(ErrorData::internal_error(
                    "could not create Code Mode input state",
                    None,
                ));
            };
            run.expires = Instant::now() + run.ttl;
            run.resting = false;
            if let Some(record) = &run.record {
                // On disk before the caller can hold the state.
                record.keep(&state, &run.binding, run.ttl).await;
            }
            park(state.clone(), run)?;
            tracing::info!(
                surface = "mcp",
                service = "codemode",
                action = "codemode.input.inline",
                request_count = input_requests.len(),
                "returning upstream input request to the caller"
            );
            let mut result = InputRequiredResult::from_input_requests(input_requests);
            result.request_state = Some(state);
            Ok(CallToolResponse::InputRequired(result))
        }
    }
}

/// Stop the run that rests under STATE if its client does not come back.
async fn stop_if_abandoned(state: String) {
    tokio::time::sleep(REST_TTL).await;
    let run = parked()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&state);
    if let Some(run) = run {
        tracing::info!(
            surface = "mcp",
            service = "codemode",
            action = "codemode.input.abandoned",
            "the client left a Code Mode run during a sign-in; run cancelled"
        );
        run.cancel.cancel();
    }
}

/// Keep RUN under STATE. Without room for it the run stops.
fn park(state: String, run: ParkedRun) -> Result<(), ErrorData> {
    let mut map = parked().lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    map.retain(|_, entry| {
        let live = entry.expires > now;
        if !live {
            entry.cancel.cancel();
        }
        live
    });
    let (most, most_per_owner) = if run.resting {
        (MAX_RESTING, MAX_RESTING_PER_OWNER)
    } else {
        (MAX_PARKED, MAX_PARKED_PER_OWNER)
    };
    let alike = || map.values().filter(|entry| entry.resting == run.resting);
    let own = alike().filter(|entry| entry.owner == run.owner).count();
    if alike().count() >= most || own >= most_per_owner {
        run.cancel.cancel();
        return Err(ErrorData::invalid_request(
            "too many Code Mode runs are waiting for input; answer or let one expire first. Calls this run had made may have taken effect, so check before you run the script again",
            None,
        ));
    }
    map.insert(state, run);
    Ok(())
}

/// Where a run's input requests go, and how long each may wait.
pub(crate) struct InlineInput {
    pub(crate) asks: mpsc::Receiver<InputAsk>,
    /// An ask already taken off `asks` (a run that could not be promoted).
    pub(crate) first: Option<InputAsk>,
    pub(crate) owner: String,
    pub(crate) binding: String,
    pub(crate) wait: Duration,
    /// What the run is doing, for the request that resumes it.
    pub(crate) progress: RunProgress,
    /// See [`labby_codemode::CodeModeInputBroker::finishing_outside`].
    pub(crate) outside: Arc<Outside>,
    /// Outlives this process, so a later one can say what the run did.
    pub(crate) record: Option<Arc<RunRecorder>>,
}

/// Poll `run` inline; if it asks for input, park it and return
/// `input_required`. `cancel` must be the token the run honors. The run must
/// already carry any task-locals it needs: once parked it is driven on its
/// own Tokio task.
pub(crate) async fn run_with_inline_input(
    request_cancel: &CancellationToken,
    cancel: CancellationToken,
    mut run: RunFuture,
    input: InlineInput,
) -> Result<CallToolResponse, ErrorData> {
    let InlineInput {
        mut asks,
        first,
        owner,
        binding,
        wait,
        progress,
        outside,
        record,
    } = input;
    let first = match first {
        Some(first) => first,
        None => tokio::select! {
            biased;
            () = request_cancel.cancelled() => {
                cancel.cancel();
                return run.await.map(Into::into);
            }
            result = &mut run => return result.map(Into::into),
            ask = asks.recv() => match ask {
                Some(ask) => ask,
                None => return run.await.map(Into::into),
            },
        },
    };
    let (events_tx, events) = mpsc::channel(4);
    let (answers, answers_rx) = mpsc::channel(4);
    tokio::spawn(drive(
        run,
        asks,
        first,
        events_tx,
        answers_rx,
        cancel.clone(),
        wait,
        record.clone(),
    ));
    let parked = ParkedRun {
        owner,
        binding,
        expires: Instant::now() + wait,
        ttl: wait,
        events,
        answers,
        cancel,
        progress,
        outside,
        rests: 0,
        resting: false,
        record,
    };
    next_response(parked, request_cancel).await
}

/// Consume `state` and deliver `answers` to the parked run, then return its
/// next prompt or final result. `None` when no such run is parked here.
/// `progress` is the retry's own, and reports the parked run from here on.
pub(crate) async fn resume(
    request_cancel: &CancellationToken,
    state: &str,
    answers: CodeModeInputResponses,
    owner: &str,
    binding: &str,
    progress: &RunProgress,
) -> Option<Result<CallToolResponse, ErrorData>> {
    let run = parked()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(state)?;
    if run.expires <= Instant::now() || run.owner != owner || run.binding != binding {
        // Fail closed: a state presented by another owner or for other code
        // never reaches the run, and the run does not survive the attempt.
        run.cancel.cancel();
        return Some(Err(expired_error()));
    }
    // The run may have finished while parked (for example its own timeout
    // fired); its final result is still waiting on the event channel, so
    // deliver it rather than an expiry error.
    progress.follow(&run.progress);
    if !run.resting {
        drop(run.answers.send(answers).await);
    }
    Some(next_response(run, request_cancel).await)
}

#[cfg(test)]
#[path = "codemode_input_inline_tests.rs"]
mod tests;
