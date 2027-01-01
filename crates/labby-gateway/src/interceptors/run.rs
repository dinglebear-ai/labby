//! One phase of one call: order, blocking and failure rules of SEP-2624.
//!
//! Sending (Labby to a server, and Labby's own answers to an app): change,
//! then check, then record. Receiving (the reverse): check, then change, then
//! record. Changers run one after the other, lowest priority first, then by
//! name; checkers run together. Either the whole phase applies or none of it.

use std::cmp::Reverse;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{BoxFuture, join_all};
use labby_runtime::agent_error::{
    AgentRecoveryAction, AgentRecoveryAdvice, AgentSameArgumentsRetry, sanitize_error_text,
};
use labby_runtime::mcp_extensions::interceptors::{InterceptorMode, InterceptorPhase};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::time::Instant;

use super::host::json_size;
use super::payload::check_change;
use super::policy::{ActiveInterceptor, ListedInterceptor};
use super::status::{InterceptorTally, Outcome};
use super::wire::{InterceptorKind, InvokeContext, InvokeParams, InvokeResult, Severity};

/// Longest text of an interceptor that reaches the caller or the log.
const MAX_MESSAGE_CHARS: usize = 512;
/// Most validation messages that reach the caller.
const MAX_MESSAGES: usize = 20;
/// Recordings one server has sent or waiting at once. Further ones are dropped
/// and counted.
const MAX_WAITING_RECORDINGS: usize = 64;
/// How much those hold together as JSON. A larger one still goes out alone.
const MAX_WAITING_BYTES: u32 = 32 * 1024 * 1024;
/// Most recordings one server gets at once.
const MAX_RECORDINGS_PER_SERVER: usize = 3;

/// The recording slots of each server, so that a stuck one costs no other.
#[derive(Debug, Default)]
pub struct RecorderSlots(dashmap::DashMap<String, Arc<ServerSlots>>);

#[derive(Debug)]
struct ServerSlots {
    sending: Semaphore,
    waiting: Semaphore,
    waiting_bytes: Semaphore,
}

impl RecorderSlots {
    fn of(&self, server: &str) -> Arc<ServerSlots> {
        Arc::clone(&self.0.entry(server.to_owned()).or_insert_with(|| {
            // Leave room for the server's checks and tools.
            let room = crate::upstream::pool::upstream_call_concurrency().saturating_sub(1);
            Arc::new(ServerSlots {
                sending: Semaphore::new(room.clamp(1, MAX_RECORDINGS_PER_SERVER)),
                waiting: Semaphore::new(MAX_WAITING_RECORDINGS),
                waiting_bytes: Semaphore::new(MAX_WAITING_BYTES as usize),
            })
        }))
    }
}

/// Calls an interceptor on its server.
pub trait InterceptorLink: Send + Sync {
    /// Send one `interceptor/invoke`. Dropping the future gives up on it.
    fn invoke<'a>(
        &'a self,
        server: &'a str,
        params: Value,
        intercepted_server: Option<&'a str>,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<Value, String>>;
}

/// Which way a payload crosses Labby's edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Sending,
    Receiving,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidationError {
    pub interceptor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
    pub severity: &'static str,
}

/// Why a call or its answer was held back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefusalCause {
    /// A checker said no.
    Refused(Vec<ValidationError>),
    /// An interceptor that must run did not.
    Failed {
        interceptor: String,
        reason: String,
        kind: Option<InterceptorKind>,
        timed_out: bool,
    },
    /// The caller gave up meanwhile.
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterceptorRefusal {
    pub event: &'static str,
    pub phase: InterceptorPhase,
    pub cause: RefusalCause,
}

impl InterceptorRefusal {
    /// Stable Labby error kind.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self.cause {
            RefusalCause::Refused(_) => "interceptor_refused",
            RefusalCause::Failed { .. } => "interceptor_failed",
            RefusalCause::Cancelled => "cancelled",
        }
    }

    /// What to do about it, where the advice for its kind does not fit: the
    /// call already ran, so changing and repeating it can repeat its effects.
    #[must_use]
    pub fn recovery(&self) -> Option<AgentRecoveryAdvice> {
        self.may_have_run().then(withheld_recovery)
    }

    /// Whether the server may already have acted on the call.
    #[must_use]
    pub fn may_have_run(&self) -> bool {
        self.phase == InterceptorPhase::Response
    }

    #[must_use]
    pub fn message(&self) -> String {
        let what = match self.phase {
            InterceptorPhase::Request => "The call was not made",
            InterceptorPhase::Response => {
                "The call ran, but its result was withheld, so repeating it can repeat its effects"
            }
        };
        match &self.cause {
            RefusalCause::Refused(errors) => {
                let reasons: Vec<String> = errors
                    .iter()
                    .map(|error| format!("{}: {}", error.interceptor, error.message))
                    .collect();
                format!("{what}. An interceptor refused it. {}", reasons.join("; "))
            }
            RefusalCause::Failed {
                interceptor,
                reason,
                ..
            } => format!("{what}. Interceptor {interceptor} has to run and could not: {reason}"),
            RefusalCause::Cancelled => format!("{what}. It was cancelled."),
        }
    }

    /// The JSON-RPC error SEP-2624 defines, with Labby's kind beside it.
    #[must_use]
    pub fn to_error_data(&self) -> rmcp::ErrorData {
        let mut data = json!({
            "kind": self.kind(),
            "event": self.event,
            "phase": self.phase,
            "side_effects": if self.may_have_run() { "possible" } else { "none_expected" },
        });
        if let Some(recovery) = self.recovery() {
            data["recovery"] = json!(recovery);
        }
        let code = match &self.cause {
            RefusalCause::Refused(errors) => {
                data["validationErrors"] = json!(errors);
                -32602
            }
            RefusalCause::Failed {
                interceptor,
                kind,
                timed_out,
                ..
            } => {
                data["failedInterceptor"] = json!(interceptor);
                if *timed_out {
                    -32000
                } else if *kind == Some(InterceptorKind::Validation) {
                    -32602
                } else {
                    -32603
                }
            }
            RefusalCause::Cancelled => -32603,
        };
        rmcp::ErrorData::new(rmcp::model::ErrorCode(code), self.message(), Some(data))
    }
}

/// Everything about one call that its two phases share.
pub struct CallPlan {
    pub event: &'static str,
    /// Server the call goes to, if known.
    pub target: Option<String>,
    pub interceptors: Vec<ListedInterceptor>,
    pub context: InvokeContext,
    pub total_timeout: Duration,
    pub link: Arc<dyn InterceptorLink>,
    pub tally: Arc<InterceptorTally>,
    pub slots: Arc<RecorderSlots>,
}

/// A payload its interceptors let through, and the recorders still to be told.
pub struct PhaseOutcome {
    pub payload: Value,
    pub changed: bool,
    pub recordings: Recordings,
}

/// Recorders to tell once the payload is really used.
#[derive(Default)]
pub struct Recordings(Vec<Recording>);

struct Recording {
    server: String,
    name: String,
    event: &'static str,
    config: Option<serde_json::Map<String, Value>>,
    context: InvokeContext,
    /// Shared with the other recorders of the call.
    payload: Arc<Value>,
    bytes: usize,
    target: Option<String>,
    phase: InterceptorPhase,
    timeout: Duration,
    slots: Arc<ServerSlots>,
    link: Arc<dyn InterceptorLink>,
    tally: Arc<InterceptorTally>,
}

impl Recordings {
    /// Tell them in the background. They never hold a call up or fail it.
    pub fn send(self) {
        for recording in self.0 {
            tokio::spawn(recording.send());
        }
    }
}

impl Recording {
    /// It waits for its turn at most as long as it may take, so a stuck recorder
    /// does not pile up payloads.
    async fn deliver(&self) -> Result<(), String> {
        let _waiting = self
            .slots
            .waiting
            .try_acquire()
            .map_err(|_| "too many recordings are still on their way".to_owned())?;
        let bytes = u32::try_from(self.bytes)
            .map_or(MAX_WAITING_BYTES, |bytes| bytes.min(MAX_WAITING_BYTES));
        let _bytes = self
            .slots
            .waiting_bytes
            .try_acquire_many(bytes)
            .map_err(|_| "recordings on their way hold too much".to_owned())?;
        let _sending = tokio::time::timeout(self.timeout, self.slots.sending.acquire())
            .await
            .map_err(|_| "earlier recordings took too long".to_owned())?;
        let params = json!(InvokeParams {
            name: &self.name,
            event: self.event,
            phase: self.phase,
            payload: &self.payload,
            config: self.config.as_ref(),
            timeout_ms: u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX),
            context: &self.context,
        });
        let sent = self
            .link
            .invoke(&self.server, params, self.target.as_deref(), self.timeout);
        let answer = tokio::time::timeout(self.timeout, sent)
            .await
            .map_err(|_| unanswered(self.timeout))??;
        match read_answer(answer, InterceptorKind::Sink, self.phase)? {
            InvokeResult::Sink { recorded: true } => Ok(()),
            _ => Err("it did not record the call".to_owned()),
        }
    }

    async fn send(self) {
        let result = self.deliver().await;
        let Err(reason) = result else {
            self.tally
                .finished(&self.server, &self.name, Outcome::Passed);
            return;
        };
        let reason = sanitize_error_text(&reason, MAX_MESSAGE_CHARS);
        self.tally.failed(&self.server, &self.name, &reason);
        tracing::warn!(
            surface = "dispatch",
            service = "interceptors",
            action = "interceptor.record",
            interceptor = %self.name,
            interceptor_server = %self.server,
            reason = %reason,
            "recorder failed; the call went on"
        );
    }
}

fn unanswered(timeout: Duration) -> String {
    format!("it did not answer within {} ms", timeout.as_millis())
}

struct Failure {
    reason: String,
    timed_out: bool,
}

impl From<String> for Failure {
    fn from(reason: String) -> Self {
        Self {
            reason: sanitize_error_text(&reason, MAX_MESSAGE_CHARS),
            timed_out: false,
        }
    }
}

fn withheld_recovery() -> AgentRecoveryAdvice {
    AgentRecoveryAdvice {
        action: AgentRecoveryAction::InspectAndEscalate,
        same_arguments: AgentSameArgumentsRetry::Never,
        guidance: "The call already ran and only its answer was held back. Do not repeat it, changed or not. Tell the user, and check what it did some other way if you need to know.".to_owned(),
        retry_after_ms: None,
    }
}

fn label(interceptor: &ActiveInterceptor) -> String {
    format!("{}/{}", interceptor.entry.server, interceptor.entry.name)
}

impl CallPlan {
    /// Whether anything has to run in PHASE.
    #[must_use]
    pub fn covers(&self, phase: InterceptorPhase) -> bool {
        self.interceptors
            .iter()
            .any(|one| one.applies(self.event, phase))
    }

    /// Run PHASE over PAYLOAD.
    ///
    /// # Errors
    /// A checker refused, or an interceptor that must run failed.
    pub async fn run(
        &self,
        phase: InterceptorPhase,
        direction: Direction,
        payload: Value,
    ) -> Result<PhaseOutcome, InterceptorRefusal> {
        let deadline = Instant::now() + self.total_timeout;
        self.run_until(phase, direction, payload, deadline).await
    }

    /// [`Self::run`] with a deadline that started earlier.
    pub(super) async fn run_until(
        &self,
        phase: InterceptorPhase,
        direction: Direction,
        payload: Value,
        deadline: Instant,
    ) -> Result<PhaseOutcome, InterceptorRefusal> {
        let mut active = Vec::new();
        for one in &self.interceptors {
            if !one.applies(self.event, phase) {
                continue;
            }
            match one {
                ListedInterceptor::Active(one) => active.push(one.as_ref()),
                ListedInterceptor::Unusable { entry, reason } => {
                    self.tally.failed(&entry.server, &entry.name, reason);
                    let fail_open =
                        entry.fail_open == Some(true) || entry.mode == Some(InterceptorMode::Audit);
                    tracing::warn!(
                        surface = "dispatch",
                        service = "interceptors",
                        action = "interceptor.invoke",
                        interceptor = %entry.name,
                        interceptor_server = %entry.server,
                        event = self.event,
                        phase = ?phase,
                        fail_open,
                        reason = %reason,
                        "interceptor cannot run"
                    );
                    if !fail_open {
                        return Err(self.refusal(
                            phase,
                            RefusalCause::Failed {
                                interceptor: format!("{}/{}", entry.server, entry.name),
                                reason: reason.clone(),
                                kind: None,
                                timed_out: false,
                            },
                        ));
                    }
                }
            }
        }
        let (original, mut payload) = (payload.clone(), payload);
        if direction == Direction::Sending {
            payload = self.mutate(&active, phase, deadline, payload).await?;
            self.validate(&active, phase, deadline, &payload).await?;
        } else {
            self.validate(&active, phase, deadline, &payload).await?;
            payload = self.mutate(&active, phase, deadline, payload).await?;
        }
        let sinks: Vec<_> = active
            .iter()
            .filter(|one| one.kind == InterceptorKind::Sink)
            .collect();
        let recordings = if sinks.is_empty() {
            Recordings::default()
        } else {
            let bytes = json_size(&payload);
            let shared = Arc::new(payload.clone());
            Recordings(
                sinks
                    .into_iter()
                    .map(|one| self.recording(one, phase, &shared, bytes))
                    .collect(),
            )
        };
        Ok(PhaseOutcome {
            changed: payload != original,
            payload,
            recordings,
        })
    }

    fn refusal(&self, phase: InterceptorPhase, cause: RefusalCause) -> InterceptorRefusal {
        InterceptorRefusal {
            event: self.event,
            phase,
            cause,
        }
    }

    fn params(
        &self,
        one: &ActiveInterceptor,
        phase: InterceptorPhase,
        payload: &Value,
        timeout: Duration,
    ) -> Value {
        json!(InvokeParams {
            name: &one.entry.name,
            event: self.event,
            phase,
            payload,
            config: one.entry.config.as_ref(),
            timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            context: &self.context,
        })
    }

    async fn invoke(
        &self,
        one: &ActiveInterceptor,
        phase: InterceptorPhase,
        deadline: Instant,
        payload: &Value,
    ) -> Result<InvokeResult, Failure> {
        let timeout = one
            .timeout
            .min(deadline.saturating_duration_since(Instant::now()));
        let params = self.params(one, phase, payload, timeout);
        let answer = tokio::time::timeout(
            timeout,
            self.link
                .invoke(&one.entry.server, params, self.target.as_deref(), timeout),
        )
        .await
        .map_err(|_| Failure {
            reason: unanswered(timeout),
            timed_out: true,
        })??;
        Ok(read_answer(answer, one.kind, phase)?)
    }

    /// Count and log a failure, and turn it into a refusal when the
    /// interceptor must run.
    fn failed(
        &self,
        one: &ActiveInterceptor,
        phase: InterceptorPhase,
        failure: Failure,
    ) -> Result<(), InterceptorRefusal> {
        self.tally
            .failed(&one.entry.server, &one.entry.name, &failure.reason);
        let goes_on = one.fail_open || one.mode == InterceptorMode::Audit;
        self.log(one, phase, if goes_on { "failed_open" } else { "failed" });
        tracing::warn!(
            surface = "dispatch",
            service = "interceptors",
            action = "interceptor.invoke",
            interceptor = %one.entry.name,
            interceptor_server = %one.entry.server,
            reason = %failure.reason,
            "interceptor failed"
        );
        if goes_on {
            return Ok(());
        }
        Err(self.refusal(
            phase,
            RefusalCause::Failed {
                interceptor: label(one),
                reason: failure.reason,
                kind: Some(one.kind),
                timed_out: failure.timed_out,
            },
        ))
    }

    fn log(&self, one: &ActiveInterceptor, phase: InterceptorPhase, outcome: &'static str) {
        let source = |set: bool| if set { "config" } else { "interceptor" };
        tracing::info!(
            surface = "dispatch",
            service = "interceptors",
            action = "interceptor.invoke",
            interceptor = %one.entry.name,
            interceptor_server = %one.entry.server,
            target_server = self.target.as_deref().unwrap_or("unknown"),
            event = self.event,
            phase = ?phase,
            mode = ?one.mode,
            mode_source = source(one.entry.mode.is_some()),
            fail_open = one.fail_open,
            fail_open_source = source(one.entry.fail_open.is_some()),
            outcome,
            "interceptor ran"
        );
    }

    async fn validate(
        &self,
        active: &[&ActiveInterceptor],
        phase: InterceptorPhase,
        deadline: Instant,
        payload: &Value,
    ) -> Result<(), InterceptorRefusal> {
        let checkers = active
            .iter()
            .filter(|one| one.kind == InterceptorKind::Validation);
        let answers =
            join_all(checkers.map(|one| async move {
                (*one, self.invoke(one, phase, deadline, payload).await)
            }))
            .await;
        let mut errors = Vec::new();
        let mut broken = None;
        for (one, answer) in answers {
            match answer {
                Ok(InvokeResult::Validation {
                    valid,
                    severity,
                    messages,
                }) => {
                    // A missing severity on a refusal is taken at its worst.
                    let refuses = !valid && severity.unwrap_or(Severity::Error) == Severity::Error;
                    let audit = one.mode == InterceptorMode::Audit;
                    self.tally.finished(
                        &one.entry.server,
                        &one.entry.name,
                        if refuses {
                            Outcome::Refused
                        } else {
                            Outcome::Passed
                        },
                    );
                    self.log(
                        one,
                        phase,
                        match (refuses, audit) {
                            (true, true) => "would_refuse",
                            (true, false) => "refused",
                            (false, _) if !valid => "warned",
                            (false, _) => "passed",
                        },
                    );
                    if refuses && !audit {
                        errors.extend(validation_errors(one, messages));
                    }
                }
                Ok(_) => unreachable!("read_answer checks the type"),
                Err(failure) => {
                    if let Err(refusal) = self.failed(one, phase, failure) {
                        broken.get_or_insert(refusal);
                    }
                }
            }
        }
        // A clear no says more than a broken checker beside it.
        if !errors.is_empty() {
            errors.truncate(MAX_MESSAGES);
            return Err(self.refusal(phase, RefusalCause::Refused(errors)));
        }
        broken.map_or(Ok(()), Err)
    }

    async fn mutate(
        &self,
        active: &[&ActiveInterceptor],
        phase: InterceptorPhase,
        deadline: Instant,
        mut payload: Value,
    ) -> Result<Value, InterceptorRefusal> {
        let mut changers: Vec<&ActiveInterceptor> = active
            .iter()
            .copied()
            .filter(|one| one.kind == InterceptorKind::Mutation)
            .collect();
        changers.sort_by(|a, b| {
            (a.priority(phase), &a.entry.name, &a.entry.server).cmp(&(
                b.priority(phase),
                &b.entry.name,
                &b.entry.server,
            ))
        });
        for one in changers {
            let changed = match self.invoke(one, phase, deadline, &payload).await {
                Ok(InvokeResult::Mutation {
                    modified: true,
                    payload: Some(changed),
                }) => check_change(self.event, phase, &payload, changed)
                    .map(Some)
                    .map_err(Failure::from),
                Ok(InvokeResult::Mutation { modified: true, .. }) => {
                    Err("it says it changed the payload but sent none"
                        .to_owned()
                        .into())
                }
                Ok(_) => Ok(None),
                Err(failure) => Err(failure),
            };
            match changed {
                Ok(Some(changed)) => {
                    self.tally
                        .finished(&one.entry.server, &one.entry.name, Outcome::Changed);
                    if one.mode == InterceptorMode::Audit {
                        self.log(one, phase, "would_change");
                    } else {
                        self.log(one, phase, "changed");
                        payload = changed;
                    }
                }
                Ok(None) => {
                    self.tally
                        .finished(&one.entry.server, &one.entry.name, Outcome::Passed);
                    self.log(one, phase, "passed");
                }
                Err(failure) => self.failed(one, phase, failure)?,
            }
        }
        Ok(payload)
    }

    fn recording(
        &self,
        one: &ActiveInterceptor,
        phase: InterceptorPhase,
        payload: &Arc<Value>,
        bytes: usize,
    ) -> Recording {
        self.log(one, phase, "recording");
        Recording {
            server: one.entry.server.clone(),
            name: one.entry.name.clone(),
            event: self.event,
            config: one.entry.config.clone(),
            context: self.context.clone(),
            payload: Arc::clone(payload),
            bytes,
            target: self.target.clone(),
            phase,
            timeout: one.timeout,
            slots: self.slots.of(&one.entry.server),
            link: Arc::clone(&self.link),
            tally: Arc::clone(&self.tally),
        }
    }
}

/// Parse an answer and hold it to what was asked.
fn read_answer(
    answer: Value,
    kind: InterceptorKind,
    phase: InterceptorPhase,
) -> Result<InvokeResult, String> {
    if let Some(own) = answer.get("phase")
        && *own != json!(phase)
    {
        return Err("it answered for the other phase".to_owned());
    }
    // The parser's own words can quote the payload.
    let result: InvokeResult = serde_json::from_value(answer)
        .map_err(|_| "its answer is not a valid interceptor result".to_owned())?;
    let own = match result {
        InvokeResult::Validation { .. } => InterceptorKind::Validation,
        InvokeResult::Mutation { .. } => InterceptorKind::Mutation,
        InvokeResult::Sink { .. } => InterceptorKind::Sink,
    };
    if own == kind {
        Ok(result)
    } else {
        Err("its answer has another type than it declares".to_owned())
    }
}

fn validation_errors(
    one: &ActiveInterceptor,
    mut messages: Vec<super::wire::ValidationMessage>,
) -> Vec<ValidationError> {
    // Messages that explain the refusal come first, so the cap keeps them.
    messages.sort_by_key(|message| Reverse(message.severity == Some(Severity::Error)));
    let mut errors: Vec<ValidationError> = messages
        .into_iter()
        .map(|message| ValidationError {
            interceptor: label(one),
            path: message
                .path
                .map(|path| sanitize_error_text(&path, MAX_MESSAGE_CHARS)),
            message: sanitize_error_text(&message.message, MAX_MESSAGE_CHARS),
            severity: match message.severity {
                Some(Severity::Info) => "info",
                Some(Severity::Warn) => "warn",
                Some(Severity::Error) | None => "error",
            },
        })
        .collect();
    if errors.is_empty() {
        errors.push(ValidationError {
            interceptor: label(one),
            path: None,
            message: "it gave no reason".to_owned(),
            severity: "error",
        });
    }
    errors
}

#[cfg(test)]
mod tests;
