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
use std::sync::{Arc, Mutex, PoisonError};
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
}

#[derive(Debug)]
struct ClockState {
    /// Deadline the run would have without any pause.
    base: Instant,
    /// Total time already spent paused.
    paused: Duration,
    /// Number of live [`ClockPause`] guards.
    parked: usize,
    /// When the current pause began, while `parked > 0`.
    parked_since: Option<Instant>,
}

/// Execution-budget clock that stops while the run waits on a person.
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
                paused: Duration::ZERO,
                parked: 0,
                parked_since: None,
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ClockState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Current effective deadline. While paused, the remaining budget is
    /// frozen, so the deadline advances with the wall clock.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        let state = self.lock();
        let running = state
            .parked_since
            .map(|since| Instant::now().saturating_duration_since(since))
            .unwrap_or_default();
        state.base + state.paused + running
    }

    /// Whether the run is waiting on a person right now.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.lock().parked > 0
    }

    /// Whether less than `reserve` of the budget remains and the clock is
    /// running. A paused clock never expires.
    #[must_use]
    pub fn expired(&self, reserve: Duration) -> bool {
        let state = self.lock();
        state.parked == 0 && Instant::now() + reserve >= state.base + state.paused
    }

    /// Total time spent paused so far, including a pause in progress.
    #[must_use]
    pub fn paused_total(&self) -> Duration {
        let state = self.lock();
        state.paused
            + state
                .parked_since
                .map(|since| Instant::now().saturating_duration_since(since))
                .unwrap_or_default()
    }

    /// Stop the budget until the returned guard drops. Pauses nest: the clock
    /// runs again when the last guard is gone.
    #[must_use]
    pub fn pause(self: &Arc<Self>) -> ClockPause {
        let mut state = self.lock();
        if state.parked == 0 {
            state.parked_since = Some(Instant::now());
        }
        state.parked += 1;
        ClockPause {
            clock: Arc::clone(self),
        }
    }

    /// Resolve when the budget (less `reserve`) is used up. Never resolves
    /// while paused.
    pub async fn sleep_until_expired(&self, reserve: Duration) {
        loop {
            if self.expired(reserve) {
                return;
            }
            let target = self
                .deadline()
                .checked_sub(reserve)
                .unwrap_or_else(Instant::now);
            // A paused clock's deadline keeps moving, so wake at least once a
            // second to notice the end of a pause promptly.
            let target = if self.is_paused() {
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
        if state.parked == 0
            && let Some(since) = state.parked_since.take()
        {
            state.paused += Instant::now().saturating_duration_since(since);
        }
    }
}

/// Run-scoped handle the host uses to forward an upstream's input requests.
/// Present in [`crate::host::ExecCtx::input`] only when the surface installed
/// a broker.
#[derive(Clone)]
pub struct RunInput {
    broker: Arc<dyn CodeModeInputBroker>,
    clock: Arc<RunClock>,
}

impl fmt::Debug for RunInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunInput").finish_non_exhaustive()
    }
}

impl RunInput {
    pub(crate) fn new(broker: Arc<dyn CodeModeInputBroker>, clock: Arc<RunClock>) -> Self {
        Self { broker, clock }
    }

    /// Forward `requests` and wait for the answers with the run's budget
    /// paused.
    pub async fn request(
        &self,
        requests: CodeModeInputRequests,
    ) -> Result<CodeModeInputResponses, CodeModeInputError> {
        let _pause = self.clock.pause();
        self.broker.request_input(requests).await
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
}
