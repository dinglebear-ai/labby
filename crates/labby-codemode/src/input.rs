//! Human-in-the-loop input for Code Mode runs.
//!
//! An upstream tool reached from a Code Mode script may answer a call with an
//! MCP `input_required` result (for example an elicitation form). The host
//! forwards those requests to whoever can answer them through a
//! [`CodeModeInputBroker`] that the surface adapter installs on the
//! [`crate::CodeModeBroker`]. The kernel stays protocol-neutral: requests and
//! responses are opaque JSON maps keyed by the input key.
//!
//! While a run waits for a person, its execution budget is paused by the
//! [`RunClock`]: compute and upstream time still count against
//! `code_mode.timeout_ms`, the human's think time does not. The broker owns
//! its own ceiling for one wait.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Map, Value};
use tokio::time::Instant;

/// Outstanding input requests, keyed by a run-unique input key. Each value is
/// a serialized MCP `InputRequest` (`{"method": ..., "params": ...}`).
pub type CodeModeInputRequests = Map<String, Value>;

/// Answers to [`CodeModeInputRequests`], keyed by the same input keys.
pub type CodeModeInputResponses = Map<String, Value>;

/// Why a forwarded input request produced no answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeModeInputError {
    /// The run, its task, or the caller's request was cancelled.
    Cancelled,
    /// Nobody answered within the broker's wait ceiling.
    TimedOut,
    /// The broker cannot deliver this request (for example the caller cannot
    /// show an elicitation form, or too many prompts are pending).
    Unavailable(String),
}

impl fmt::Display for CodeModeInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("the input request was cancelled"),
            Self::TimedOut => f.write_str("nobody answered the input request in time"),
            Self::Unavailable(message) => f.write_str(message),
        }
    }
}

/// Delivers input requests raised during a run to a person and returns the
/// answers. Implemented by the surface adapter (MCP task or inline MRTR).
pub trait CodeModeInputBroker: Send + Sync {
    /// Surface `requests` and wait for every answer, or fail.
    fn request_input(
        &self,
        requests: CodeModeInputRequests,
    ) -> BoxFuture<'_, Result<CodeModeInputResponses, CodeModeInputError>>;

    /// Client capabilities (MCP `ClientCapabilities` JSON) the host may
    /// advertise to an upstream on calls made with this broker. Only input
    /// kinds the broker can actually deliver belong here.
    fn client_capabilities(&self) -> Option<Value>;

    /// Told when the person starts (`true`) and ends (`false`) something they
    /// agreed to outside the app. A surface whose client waits on one request
    /// uses it to let that request go meanwhile.
    fn finishing_outside(&self, _busy: bool) {}

    /// Resolves once the surface can wait no longer for what the person does
    /// outside the app.
    fn outside_over(&self) -> BoxFuture<'_, ()> {
        Box::pin(std::future::pending())
    }
}

#[derive(Debug)]
struct ClockState {
    /// Deadline the run would have without any credit.
    base: Instant,
    /// Total time already credited back to the budget.
    credited: Duration,
    /// Number of live [`ClockPause`] guards.
    parked: usize,
    /// Whether the runner reported it is blocked waiting for a reply, with no
    /// reply delivered since.
    runner_idle: bool,
    /// When the current credited stretch began: while a call waits on a
    /// person *and* the runner is idle.
    credit_since: Option<Instant>,
}

impl ClockState {
    fn crediting(&self) -> bool {
        self.parked > 0 && self.runner_idle
    }

    /// Start or close the credited stretch after `parked` or `runner_idle`
    /// changed.
    fn settle(&mut self) {
        match (self.crediting(), self.credit_since) {
            (true, None) => self.credit_since = Some(Instant::now()),
            (false, Some(since)) => {
                self.credited += Instant::now().saturating_duration_since(since);
                self.credit_since = None;
            }
            _ => {}
        }
    }

    fn running_credit(&self) -> Duration {
        self.credit_since
            .map(|since| Instant::now().saturating_duration_since(since))
            .unwrap_or_default()
    }
}

/// Execution-budget clock that stops while the run waits on a person.
///
/// Time is credited back only while a call waits for input **and** the runner
/// has reported that it is idle (blocked for a reply). A script that keeps
/// computing while one of its calls waits still spends its own budget, so
/// `code_mode.timeout_ms` keeps bounding active runner work.
///
/// The effective deadline only ever moves later, so a timer armed against an
/// earlier [`RunClock::deadline`] fires early at worst; callers re-check
/// [`RunClock::expired`] and re-arm.
#[derive(Debug)]
pub struct RunClock {
    state: Mutex<ClockState>,
}

impl RunClock {
    /// Clock whose budget ends at `deadline` unless paused.
    #[must_use]
    pub fn new(deadline: Instant) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ClockState {
                base: deadline,
                credited: Duration::ZERO,
                parked: 0,
                runner_idle: false,
                credit_since: None,
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ClockState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Current effective deadline. While credited, the remaining budget is
    /// frozen, so the deadline advances with the wall clock.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        let state = self.lock();
        state.base + state.credited + state.running_credit()
    }

    /// Whether the budget is stopped right now: a call waits on a person and
    /// the runner is idle.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.lock().crediting()
    }

    /// Whether less than `reserve` of the budget remains and the clock is
    /// running. A stopped clock never expires.
    #[must_use]
    pub fn expired(&self, reserve: Duration) -> bool {
        let state = self.lock();
        !state.crediting() && Instant::now() + reserve >= state.base + state.credited
    }

    /// Total time credited so far, including a stretch in progress.
    #[must_use]
    pub fn paused_total(&self) -> Duration {
        let state = self.lock();
        state.credited + state.running_credit()
    }

    /// Record whether the runner is blocked waiting for a reply. The host
    /// sets it on the runner's idle frame and clears it whenever it delivers
    /// a reply or sees other runner output.
    pub fn set_runner_idle(&self, idle: bool) {
        let mut state = self.lock();
        if state.runner_idle != idle {
            state.runner_idle = idle;
            state.settle();
        }
    }

    /// Mark a call as waiting on a person until the returned guard drops.
    /// Pauses nest. The budget stops only while the runner is also idle.
    #[must_use]
    pub fn pause(self: &Arc<Self>) -> ClockPause {
        let mut state = self.lock();
        state.parked += 1;
        state.settle();
        ClockPause {
            clock: Arc::clone(self),
        }
    }

    /// Resolve when the budget (less `reserve`) is used up. Never resolves
    /// while stopped.
    pub async fn sleep_until_expired(&self, reserve: Duration) {
        loop {
            if self.expired(reserve) {
                return;
            }
            let target = self
                .deadline()
                .checked_sub(reserve)
                .unwrap_or_else(Instant::now);
            // A stopped clock's deadline keeps moving, and an idle runner may
            // start computing again, so wake at least once a second while a
            // call waits on a person.
            let waiting = self.lock().parked > 0;
            let target = if waiting {
                target.min(Instant::now() + Duration::from_secs(1))
            } else {
                target
            };
            tokio::time::sleep_until(target).await;
        }
    }
}

/// Keeps a [`RunClock`] paused while alive.
#[derive(Debug)]
pub struct ClockPause {
    clock: Arc<RunClock>,
}

impl Drop for ClockPause {
    fn drop(&mut self) {
        let mut state = self.clock.lock();
        state.parked = state.parked.saturating_sub(1);
        state.settle();
    }
}

/// Reserved for the keys of a question that Labby asks on its own account, such
/// as before a call that cannot be undone, so that the run's status says who is
/// asking.
/// The keys of a question that comes from a call start with that call.
pub const LABBY_INPUT_KEY_PREFIX: &str = "labby.";

fn asker(requests: &CodeModeInputRequests) -> crate::progress::Asker {
    if requests
        .keys()
        .all(|key| key.starts_with(LABBY_INPUT_KEY_PREFIX))
    {
        crate::progress::Asker::Labby
    } else {
        crate::progress::Asker::Server
    }
}

/// Keeps a run's budget paused, and its surface informed, while a person
/// finishes something outside the app.
pub struct OutsideWait {
    broker: Arc<dyn CodeModeInputBroker>,
    _pause: ClockPause,
    _waiting: Option<crate::progress::WaitingGuard>,
}

impl OutsideWait {
    /// See [`CodeModeInputBroker::outside_over`].
    pub async fn over(&self) {
        self.broker.outside_over().await;
    }
}

impl Drop for OutsideWait {
    fn drop(&mut self) {
        self.broker.finishing_outside(false);
    }
}

/// Recognizes a run without keeping it alive.
#[derive(Clone, Debug)]
pub struct RunMark(Weak<RunClock>);

impl RunMark {
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.0.strong_count() > 0
    }

    #[must_use]
    pub fn is_of(&self, input: &RunInput) -> bool {
        std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(&input.clock))
    }
}

/// Run-scoped handle the host uses to forward an upstream's input requests.
/// Present in [`crate::host::ExecCtx::input`] only when the surface installed
/// a broker.
#[derive(Clone)]
pub struct RunInput {
    broker: Arc<dyn CodeModeInputBroker>,
    clock: Arc<RunClock>,
    progress: Option<crate::progress::CallProgress>,
}

impl fmt::Debug for RunInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunInput").finish_non_exhaustive()
    }
}

impl RunInput {
    /// Handle that forwards through `broker` and pauses `clock` while it
    /// waits. Hosts and their tests build one when a surface installs a broker.
    #[must_use]
    pub fn new(broker: Arc<dyn CodeModeInputBroker>, clock: Arc<RunClock>) -> Self {
        Self {
            broker,
            clock,
            progress: None,
        }
    }

    /// Show in the run's progress that this call waits for a person.
    #[must_use]
    pub(crate) fn with_progress(mut self, progress: crate::progress::CallProgress) -> Self {
        self.progress = Some(progress);
        self
    }

    /// Forward `requests` and wait for the answers with the run's budget
    /// paused.
    pub async fn request(
        &self,
        requests: CodeModeInputRequests,
    ) -> Result<CodeModeInputResponses, CodeModeInputError> {
        let _pause = self.clock.pause();
        let _waiting = self
            .progress
            .as_ref()
            .map(|progress| progress.waiting(asker(&requests)));
        let call = crate::recorder::RecordedCall::current();
        if let Some(call) = &call {
            call.waits(true).await;
        }
        let answers = self.broker.request_input(requests).await;
        if let Some(call) = &call
            && !call.waits(false).await
            && answers.is_ok()
        {
            return Err(CodeModeInputError::Unavailable(
                "Labby could not record the answer on disk, so it did not pass it on".to_owned(),
            ));
        }
        answers
    }

    /// The person agreed to finish something outside the app. Until the guard
    /// drops, the run's budget is paused and its surface knows.
    #[must_use]
    pub fn outside(&self) -> OutsideWait {
        self.broker.finishing_outside(true);
        OutsideWait {
            broker: Arc::clone(&self.broker),
            _pause: self.clock.pause(),
            _waiting: self
                .progress
                .as_ref()
                .map(|progress| progress.waiting(crate::progress::Asker::Labby)),
        }
    }

    /// Keep the run's budget paused until the guard drops.
    #[must_use]
    pub fn pause(&self) -> ClockPause {
        self.clock.pause()
    }

    #[must_use]
    pub fn mark(&self) -> RunMark {
        RunMark(Arc::downgrade(&self.clock))
    }

    /// Client capabilities the host may advertise upstream for this run.
    #[must_use]
    pub fn client_capabilities(&self) -> Option<Value> {
        self.broker.client_capabilities()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn pause_extends_the_deadline_by_the_paused_time() {
        let start = Instant::now();
        let clock = RunClock::new(start + Duration::from_secs(10));
        clock.set_runner_idle(true);
        tokio::time::advance(Duration::from_secs(4)).await;
        let pause = clock.pause();
        tokio::time::advance(Duration::from_secs(60)).await;
        assert!(
            !clock.expired(Duration::ZERO),
            "a paused clock never expires"
        );
        drop(pause);
        assert_eq!(clock.deadline(), start + Duration::from_secs(70));
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(!clock.expired(Duration::ZERO));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(clock.expired(Duration::ZERO));
    }

    #[tokio::test(start_paused = true)]
    async fn nested_pauses_resume_only_after_the_last_guard() {
        let start = Instant::now();
        let clock = RunClock::new(start + Duration::from_secs(10));
        clock.set_runner_idle(true);
        let first = clock.pause();
        let second = clock.pause();
        tokio::time::advance(Duration::from_secs(30)).await;
        drop(first);
        assert!(clock.is_paused());
        tokio::time::advance(Duration::from_secs(30)).await;
        drop(second);
        assert!(!clock.is_paused());
        assert_eq!(clock.paused_total(), Duration::from_secs(60));
    }

    #[tokio::test(start_paused = true)]
    async fn sleep_until_expired_waits_out_a_pause() {
        let start = Instant::now();
        let clock = RunClock::new(start + Duration::from_secs(2));
        clock.set_runner_idle(true);
        let pause = clock.pause();
        let waiter = {
            let clock = Arc::clone(&clock);
            tokio::spawn(async move {
                clock.sleep_until_expired(Duration::ZERO).await;
                Instant::now()
            })
        };
        tokio::time::advance(Duration::from_secs(5)).await;
        drop(pause);
        let fired = waiter.await.unwrap();
        assert!(fired >= start + Duration::from_secs(7));
        assert!(fired < start + Duration::from_secs(9));
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_runner_spends_its_budget_while_a_call_waits() {
        let start = Instant::now();
        let clock = RunClock::new(start + Duration::from_secs(10));
        let pause = clock.pause();
        // The runner is computing (no idle frame): nothing is credited.
        tokio::time::advance(Duration::from_secs(11)).await;
        assert!(clock.expired(Duration::ZERO));
        assert_eq!(clock.paused_total(), Duration::ZERO);
        drop(pause);
    }

    #[tokio::test(start_paused = true)]
    async fn credit_stops_when_a_reply_wakes_the_runner() {
        let start = Instant::now();
        let clock = RunClock::new(start + Duration::from_secs(10));
        let _pause = clock.pause();
        clock.set_runner_idle(true);
        tokio::time::advance(Duration::from_secs(20)).await;
        clock.set_runner_idle(false);
        tokio::time::advance(Duration::from_secs(9)).await;
        assert!(!clock.expired(Duration::ZERO));
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(clock.expired(Duration::ZERO));
        assert_eq!(clock.paused_total(), Duration::from_secs(20));
    }
}
