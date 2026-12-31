//! Generic timed-capability-call skeleton shared by `tools_call`, `resources_read`,
//! and `prompts_get`.
//!
//! The three capability modules each follow the same structure:
//!
//! 1. Record start time + build `UpstreamRequestLog`.
//! 2. Optionally acquire a subject-scoped peer (OAuth path) or the pool peer (normal path).
//! 3. Issue the RPC with `tokio::time::timeout`.
//! 4. On success: check the response size cap, record circuit-breaker success, log finish.
//! 5. On upstream error: distinguish valid MCP application errors from broken
//!    transport/protocol state, updating connection health only for the latter.
//! 6. On timeout: record circuit-breaker failure, evict subject connection, log error.
//!
//! `timed_capability_call` encapsulates steps 3–6 so each capability module only
//! declares its own peer-acquisition and response-normalization logic.

use std::any::Any;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::super::types::UpstreamCapability;
use super::UpstreamPool;
use super::helpers::max_response_bytes;
use super::logging::{
    UpstreamRequestLog, log_upstream_request_cancelled, log_upstream_request_error,
    log_upstream_request_finish,
};
use super::usage_record::{record_usage_call, record_usage_call_with_response};

fn queued_permit_expired_before_dispatch(queued: bool, rpc_remaining: Duration) -> bool {
    queued && rpc_remaining.is_zero()
}

async fn queued_permit_deadline_error(
    pool: &UpstreamPool,
    event: UpstreamRequestLog<'_>,
    start: Instant,
    upstream_name: &str,
    subject: Option<&str>,
) -> CapabilityCallError {
    log_upstream_request_error(
        event,
        start.elapsed().as_millis(),
        "queue_saturated",
        None,
        None,
        None,
    );
    record_usage_call(
        pool,
        event,
        subject,
        "queue_saturated",
        start.elapsed().as_millis(),
    );
    CapabilityCallError::QueueSaturated {
        message: format!("upstream `{upstream_name}` concurrency queue timed out"),
    }
}

/// Observe a single local RPC under its existing pool admission. A future
/// that never polls cannot have queued a request. Once polled, an unproven
/// answer (including any drop) withdraws proof before that permit releases.
/// The local answer does not establish durable remote-application completion.
struct RpcReceipt {
    source: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    polled: bool,
    locally_answered: bool,
}

impl RpcReceipt {
    fn new(pool: &UpstreamPool) -> Self {
        Self {
            source: pool.rolling_source.clone(),
            polled: false,
            locally_answered: false,
        }
    }

    fn observe<R: 'static>(&mut self, outcome: &RawCallOutcome<R>, event: UpstreamRequestLog<'_>) {
        self.locally_answered = match outcome {
            RawCallOutcome::Ok(result) => complete_local_response(result),
            RawCallOutcome::UpstreamError(rmcp::ServiceError::McpError(_)) => true,
            _ => false,
        } && event.capability != "tasks";
    }
}

impl Drop for RpcReceipt {
    fn drop(&mut self) {
        if self.polled
            && !self.locally_answered
            && let Some(source) = &self.source
        {
            source.mark_unknown();
        }
    }
}

/// Accept only concrete, protocol-native local response types known to be
/// complete. A tool continuation/promotion or untyped extension answer
/// does not establish a settled local invocation lifecycle.
fn complete_local_response(result: &dyn Any) -> bool {
    use labby_runtime::skills::wire::{SkillsGetResult, SkillsListPage};
    use rmcp::model::{
        CallToolResponse, CallToolResult, CompleteResult, GetPromptResult, Prompt,
        ReadResourceResult, Resource, ResourceTemplate, Tool,
    };
    if let Some(tool) = result.downcast_ref::<CallToolResponse>() {
        return matches!(tool, CallToolResponse::Complete(_));
    }
    result.is::<CallToolResult>()
        || result.is::<CompleteResult>()
        || result.is::<GetPromptResult>()
        || result.is::<ReadResourceResult>()
        || result.is::<Vec<Tool>>()
        || result.is::<Vec<Resource>>()
        || result.is::<Vec<ResourceTemplate>>()
        || result.is::<Vec<Prompt>>()
        || result.is::<SkillsGetResult>()
        || result.is::<SkillsListPage<Value>>()
}

/// Wrap a caller-owned exact RPC without changing its deadline, result or
/// publication checks. This async wrapper arms only when first polled; its
/// caller already retains the appropriate pool admission through the await.
pub(super) async fn observe_local_rpc<R, E>(
    pool: &UpstreamPool,
    future: impl Future<Output = Result<R, E>>,
    locally_answered: impl FnOnce(&Result<R, E>) -> bool,
) -> Result<R, E> {
    let mut receipt = RpcReceipt::new(pool);
    receipt.polled = true;
    let result = Box::pin(future).await;
    receipt.locally_answered = locally_answered(&result);
    result
}

/// Complete wire-native response (or a valid MCP error) settles this RPC
/// locally; continuation and transport ambiguity remain unknown.
pub(super) async fn observe_exact_rpc<R: 'static>(
    pool: &UpstreamPool,
    future: impl Future<Output = Result<R, rmcp::ServiceError>>,
) -> Result<R, rmcp::ServiceError> {
    observe_local_rpc(pool, future, |result| match result {
        Ok(response) => complete_local_response(response),
        Err(rmcp::ServiceError::McpError(_)) => true,
        Err(_) => false,
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn poll_rpc_after_admission<R, Fut>(
    pool: &UpstreamPool,
    acquired: super::AcquiredUpstreamCallPermit,
    request_timeout: Duration,
    upstream_name: &str,
    event: UpstreamRequestLog<'_>,
    start: Instant,
    rpc_future: Fut,
    subject: Option<&str>,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<RawCallOutcome<R>, CapabilityCallError>
where
    R: 'static,
    Fut: Future<Output = Result<R, rmcp::ServiceError>>,
{
    let queued = acquired.queued;
    let _permit = acquired.permit;
    if queued_permit_expired_before_dispatch(
        queued,
        request_timeout.saturating_sub(start.elapsed()),
    ) {
        return Err(queued_permit_deadline_error(pool, event, start, upstream_name, subject).await);
    }
    let generation = pool.connection_generation(upstream_name, subject).await;
    let rpc_remaining = request_timeout.saturating_sub(start.elapsed());
    if queued_permit_expired_before_dispatch(queued, rpc_remaining) {
        return Err(queued_permit_deadline_error(pool, event, start, upstream_name, subject).await);
    }
    let _stdio_inflight = super::stdio_transport::register_inflight(event, generation);
    if rpc_remaining.is_zero() {
        return Ok(RawCallOutcome::Timeout);
    }

    // Dropping `rpc` stops the local wait. Prompt/resource convenience methods
    // use rmcp's best-effort drop guard; tool calls retain Labby's bounded
    // cancellation delivery for remote side effects.
    // `biased` is load-bearing: `rpc` is lazy, so an already-cancelled caller
    // must win without the request ever reaching the wire.
    let mut receipt = RpcReceipt::new(pool);
    // On the heap: this wrapper nests inside every upstream call, and an inline
    // copy per layer overflows a worker's stack in debug builds.
    let mut rpc_future = Box::pin(rpc_future);
    let rpc = tokio::time::timeout(
        rpc_remaining,
        std::future::poll_fn(|cx| {
            receipt.polled = true;
            rpc_future.as_mut().poll(cx)
        }),
    );
    let outcome = match cancel {
        Some(token) => tokio::select! {
            biased;
            () = token.cancelled() => RawCallOutcome::Cancelled,
            result = rpc => classify_timeout_result(result),
        },
        None => classify_timeout_result(rpc.await),
    };
    receipt.observe(&outcome, event);
    Ok(outcome)
}

/// Structured failure from an upstream capability call.
///
/// Most gateway surfaces preserve their historical string errors by calling
/// `to_string()`. Code Mode and the MCP upstream proxy
/// (`crates/labby/src/mcp/call_tool_upstream.rs`) consume this typed form so
/// JSON-RPC/MCP error codes survive the pool boundary instead of collapsing
/// into `upstream_error` — and so callers can tell "the upstream rejected the
/// request over a healthy connection" (`Mcp`) apart from transport-class
/// failures the pool already recorded against the circuit breaker.
#[derive(Debug)]
pub enum CapabilityCallError {
    Mcp {
        /// Boxed: `ErrorData` dominates this enum's size, and clippy's
        /// `result_large_err` fires on every `Result<_, CapabilityCallError>`
        /// in the gateway when it is stored inline.
        ///
        /// The upstream's JSON-RPC error as received (code, message and data),
        /// so the MCP proxy can return it unchanged; see
        /// `passthrough_upstream_error_data`. `message` is the bounded text
        /// for logs and `Display`.
        data: Box<rmcp::model::ErrorData>,
        message: String,
    },
    Timeout {
        message: String,
    },
    QueueSaturated {
        message: String,
    },
    /// Not sent: the upstream answered HTTP 429 and the gateway holds new
    /// connects to it until the wait `message` names (`retry after N s`).
    RateLimited {
        message: String,
    },
    ResponseTooLarge {
        message: String,
    },
    Transport {
        message: String,
    },
    Protocol {
        message: String,
    },
    /// The upstream (or the local service layer) reported the request was
    /// cancelled. Non-retryable: the caller asked for the cancellation or the
    /// work was abandoned deliberately.
    Cancelled {
        message: String,
    },
    /// The upstream kept returning `input_required` past the MRTR round cap.
    /// Surfaced as `confirmation_required` so agents know an interactive
    /// confirmation loop, not infrastructure, blocked the call.
    InputRequiredRoundsExceeded {
        message: String,
    },
    /// Gateway configuration or exposure policy keeps this capability from the
    /// caller (for example `proxy_resources = false`). A policy outcome, not an
    /// upstream fault: nothing was sent upstream and retrying cannot help.
    NotExposed {
        message: String,
    },
    Other {
        message: String,
    },
}

impl CapabilityCallError {
    pub(super) fn from_service_error(error: rmcp::ServiceError, message: String) -> Self {
        match error {
            rmcp::ServiceError::McpError(data) => Self::Mcp {
                data: Box::new(data),
                message,
            },
            rmcp::ServiceError::Timeout { .. } => Self::Timeout { message },
            rmcp::ServiceError::TransportSend(_)
            | rmcp::ServiceError::TransportClosed
            | rmcp::ServiceError::SubscriptionLagged { .. } => Self::Transport { message },
            rmcp::ServiceError::UnexpectedResponse => Self::Protocol { message },
            rmcp::ServiceError::Cancelled { .. } => Self::Cancelled { message },
            rmcp::ServiceError::InputRequiredRoundsExceeded { .. } => {
                Self::InputRequiredRoundsExceeded { message }
            }
            // `ServiceError` is `#[non_exhaustive]`; future variants fall back
            // to the generic upstream-error shape.
            _ => Self::Other { message },
        }
    }

    fn message(&self) -> &str {
        match self {
            Self::Mcp { message, .. }
            | Self::Timeout { message }
            | Self::QueueSaturated { message }
            | Self::RateLimited { message }
            | Self::ResponseTooLarge { message }
            | Self::Transport { message }
            | Self::Protocol { message }
            | Self::Cancelled { message }
            | Self::InputRequiredRoundsExceeded { message }
            | Self::NotExposed { message }
            | Self::Other { message } => message,
        }
    }
}

impl std::fmt::Display for CapabilityCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CapabilityCallError {}

/// Char cap for the upstream-authored JSON-RPC error message retained on
/// [`CapabilityCallError::Mcp`], embedded in stringified surface errors, and
/// interpolated into dispatch logs.
pub(super) const UPSTREAM_ERROR_MESSAGE_CAP_CHARS: usize = 4096;

/// Byte cap for the upstream-authored `ErrorData.data` payload retained on
/// [`CapabilityCallError::Mcp`]. Matches the Code Mode consumer's
/// `UPSTREAM_ERROR_DATA_CAP_BYTES` (`code_mode_host.rs`) so the downstream
/// re-redaction is idempotent rather than double-truncating.
const UPSTREAM_ERROR_DATA_CAP_BYTES: usize = 2048;

/// Char cap for the `kind` hint carried across an over-cap `data` replacement.
/// Stable kinds are short identifiers; anything longer is not in the downstream
/// allowlist anyway.
const UPSTREAM_ERROR_KIND_CAP_CHARS: usize = 64;

/// Bound the upstream-controlled fields of a JSON-RPC error before it is
/// logged or stored.
///
/// `ErrorData`'s `Display` interpolates both `message` and the full serialized
/// `data` value, so an unbounded upstream error would otherwise flow multi-MB
/// payloads into every log line, stringified surface error, and the retained
/// [`CapabilityCallError::Mcp`] enum. Preserve structured diagnostics while
/// redacting credentials and bounding upstream-controlled text at this boundary.
pub(super) fn bound_upstream_service_error(error: rmcp::ServiceError) -> rmcp::ServiceError {
    match error {
        rmcp::ServiceError::McpError(data) => {
            rmcp::ServiceError::McpError(bound_upstream_error_data(data))
        }
        other => other,
    }
}

/// Bound an upstream error that is about to be *stringified* rather than
/// retained as structured data.
///
/// The fan-out list passes and the relay path stringify `ServiceError` straight
/// into `record_failure_for` (stored as `*_last_error` and surfaced verbatim by
/// `gateway.status`) and into `warn!` lines. `ErrorData`'s `Display`
/// interpolates the full serialized `data`, so an upstream failing
/// `prompts/list` with a multi-MB error would otherwise wedge that payload into
/// every subsequent status response. The transient `to_string` allocation is
/// unavoidable without deeper rmcp surgery; what matters is that nothing
/// oversized is stored or logged.
pub(super) fn bounded_service_error_text(error: &rmcp::ServiceError) -> String {
    let text = match error {
        rmcp::ServiceError::McpError(data) => {
            rmcp::ServiceError::McpError(sanitized_upstream_error_data(data)).to_string()
        }
        other => other.to_string(),
    };
    labby_runtime::agent_error::sanitize_error_text(&text, UPSTREAM_ERROR_MESSAGE_CAP_CHARS)
}

fn bound_upstream_error_data(data: rmcp::model::ErrorData) -> rmcp::model::ErrorData {
    sanitized_upstream_error_data(&data)
}

/// Byte cap for an upstream JSON-RPC error retained *verbatim* on
/// [`CapabilityCallError::Mcp`] so the MCP proxy can return it to the client
/// unchanged (code, message and data). An error larger than this is a Labby
/// limit: the retained copy falls back to the bounded, redacted form.
pub(super) const UPSTREAM_ERROR_PASSTHROUGH_CAP_BYTES: usize = 256 * 1024;

/// The upstream JSON-RPC error to retain on [`CapabilityCallError::Mcp`]:
/// the upstream's own `ErrorData`, unchanged, when it fits
/// [`UPSTREAM_ERROR_PASSTHROUGH_CAP_BYTES`]; otherwise the bounded copy used
/// for logs and status.
///
/// Logs, breaker state, `gateway.status` and `CapabilityCallError`'s `Display`
/// keep using the bounded text. Only the structured payload is kept whole, so
/// a proxied `-32042` URL elicitation, `-32021` missing-capability or any
/// other protocol error reaches the client exactly as the upstream sent it.
pub(super) fn passthrough_upstream_error_data(
    data: &rmcp::model::ErrorData,
) -> rmcp::model::ErrorData {
    if serializes_within(data, UPSTREAM_ERROR_PASSTHROUGH_CAP_BYTES) {
        data.clone()
    } else {
        sanitized_upstream_error_data(data)
    }
}

/// The verbatim JSON-RPC error of a raw upstream `ServiceError`, if it is one.
/// Take it before [`bound_upstream_service_error`] consumes the error.
pub(super) fn upstream_error_passthrough(
    error: &rmcp::ServiceError,
) -> Option<rmcp::model::ErrorData> {
    match error {
        rmcp::ServiceError::McpError(data) => Some(passthrough_upstream_error_data(data)),
        _ => None,
    }
}

/// A [`CapabilityCallError`] for an upstream failure whose JSON-RPC error, if
/// any, is retained verbatim (see [`upstream_error_passthrough`]) while the
/// bounded `error` supplies every other variant.
pub(super) fn capability_error_with_passthrough(
    passthrough: Option<rmcp::model::ErrorData>,
    bounded: rmcp::ServiceError,
    message: String,
) -> CapabilityCallError {
    match passthrough {
        Some(data) => CapabilityCallError::Mcp {
            data: Box::new(data),
            message,
        },
        None => CapabilityCallError::from_service_error(bounded, message),
    }
}

// Stop serialization at the byte budget without allocating a potentially large
// upstream payload merely to measure it.
fn error_data_fits_budget(value: &Value) -> bool {
    serializes_within(value, UPSTREAM_ERROR_DATA_CAP_BYTES)
}

fn serializes_within<T: serde::Serialize + ?Sized>(value: &T, cap: usize) -> bool {
    struct Budget(usize);
    impl std::io::Write for Budget {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.0 {
                return Err(std::io::Error::other("upstream error data exceeded cap"));
            }
            self.0 -= bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(&mut Budget(cap), value).is_ok()
}

// Error diagnostics use only the byte budget; trace collection/string limits
// would discard useful metadata from otherwise small errors.
fn redact_error_metadata(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| {
                    let value = if labby_runtime::redact::is_sensitive_key(key) {
                        Value::String("[REDACTED]".into())
                    } else {
                        redact_error_metadata(value)
                    };
                    (key.clone(), value)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(redact_error_metadata).collect()),
        Value::String(text) => {
            // Reuse the owner's scalar credential heuristics without adopting
            // its 512-character trace truncation for ordinary diagnostics.
            let scalar =
                labby_runtime::redact::redact_trace_value(value, UPSTREAM_ERROR_DATA_CAP_BYTES);
            if scalar.as_str() == Some("[redacted]") {
                return scalar;
            }
            if text.starts_with("http://") || text.starts_with("https://") {
                return Value::String(labby_runtime::redact::redact_url(text));
            }
            let redacted = labby_runtime::redact::redact_secret_like_segments(text);
            // The shared free-text helper normalizes whitespace. Preserve exact
            // nonsecret diagnostics when it did not replace a credential.
            if redacted.contains("[REDACTED]") && redacted != *text {
                Value::String(redacted)
            } else {
                value.clone()
            }
        }
        _ => value.clone(),
    }
}

fn sanitized_upstream_error_data(data: &rmcp::model::ErrorData) -> rmcp::model::ErrorData {
    let mut sanitized = rmcp::model::ErrorData::new(
        data.code,
        labby_runtime::agent_error::sanitize_error_text(
            &data.message,
            UPSTREAM_ERROR_MESSAGE_CAP_CHARS,
        ),
        None,
    );
    if let Some(payload) = data.data.as_ref() {
        let mut bounded = if error_data_fits_budget(payload) {
            let redacted = redact_error_metadata(payload);
            if error_data_fits_budget(&redacted) {
                redacted
            } else {
                labby_codemode::redact_trace_value(&redacted, UPSTREAM_ERROR_DATA_CAP_BYTES)
            }
        } else {
            labby_codemode::redact_trace_value(payload, UPSTREAM_ERROR_DATA_CAP_BYTES)
        };
        // Preserve the recovery hint even when truncation drops this field. It
        // remains untrusted upstream text and must be sanitized before insertion.
        if let (Some(stub), Some(original)) = (bounded.as_object_mut(), payload.as_object())
            && let Some(kind) = original.get("kind").and_then(Value::as_str)
        {
            let kind = labby_runtime::agent_error::sanitize_error_text(
                kind,
                UPSTREAM_ERROR_KIND_CAP_CHARS,
            );
            stub.insert(
                "kind".to_string(),
                Value::String(kind.chars().take(UPSTREAM_ERROR_KIND_CAP_CHARS).collect()),
            );
        }
        sanitized.data = Some(bounded);
    }
    sanitized
}

/// Outcome of a timed capability call before size-cap enforcement.
pub(super) enum RawCallOutcome<R> {
    Ok(R),
    /// The upstream returned an error (not a timeout).
    UpstreamError(rmcp::ServiceError),
    /// The tokio timeout elapsed.
    Timeout,
    /// The caller's cancellation token fired before the upstream responded.
    ///
    /// Distinct from [`Self::Timeout`]: nothing is wrong with the upstream, so
    /// this must not feed the circuit breaker or evict the connection.
    Cancelled,
}

/// Helper to convert a `tokio::time::timeout` + `rmcp` result pair into
/// `RawCallOutcome`.
pub(super) fn classify_timeout_result<R>(
    result: Result<Result<R, rmcp::ServiceError>, tokio::time::error::Elapsed>,
) -> RawCallOutcome<R> {
    match result {
        Ok(Ok(r)) => RawCallOutcome::Ok(r),
        Ok(Err(e)) => RawCallOutcome::UpstreamError(e),
        Err(_) => RawCallOutcome::Timeout,
    }
}

/// Whether a service error indicates that the MCP connection itself is unhealthy.
///
/// A valid JSON-RPC/MCP error proves the peer is reachable and the protocol is
/// functioning. Tool-level authorization, validation, and execution failures must
/// remain visible to the caller and request logs without turning the whole upstream
/// red. Transport/protocol errors continue to feed the circuit breaker.
///
/// An HTTP 429 does not: the upstream answered and asked for fewer requests.
/// Evicting or quarantining on it made the next caller open a new session (one
/// more request against the same limit) and dropped the upstream's catalog,
/// so every Code Mode run then failed at catalog refresh.
pub(super) fn service_error_affects_connection_health(error: &rmcp::ServiceError) -> bool {
    !matches!(error, rmcp::ServiceError::McpError(_)) && !service_error_is_rate_limit(error)
}

/// Whether a transport-level failure is the upstream's HTTP 429. Only the
/// transport's own status text is read, never an MCP error an upstream wrote.
pub(super) fn service_error_is_rate_limit(error: &rmcp::ServiceError) -> bool {
    !matches!(error, rmcp::ServiceError::McpError(_))
        && super::rate_limit::is_rate_limited(&error.to_string())
}

/// Execute `rpc_future` under the pool's request timeout, enforce the
/// response-size cap (using `size_fn`), and emit structured log events.
///
/// # Parameters
///
/// - `pool` — used for circuit-breaker recording and `request_timeout`.
/// - `upstream_name` — name of the upstream, for logs and circuit-breaker keys.
/// - `capability` — which MCP capability is being exercised.
/// - `event` — pre-built `UpstreamRequestLog` (caller sets capability/item/transport).
/// - `start` — `Instant` recorded *before* peer acquisition (caller owns it so
///   elapsed time includes the peer-acquire step).
/// - `rpc_future` — the actual MCP call (`peer.call_tool(…)` / `peer.read_resource(…)` / …).
/// - `size_fn` — extracts the byte count from a successful response; use
///   `estimate_response_size` / `estimate_resource_response_size`.
/// - `subject` — `Some(subject)` when this is a subject-scoped OAuth call so that a
///   broken connection is evicted on error; `None` for the normal pool path.
/// - `error_message_fn` — builds the user-visible error string from the typed
///   upstream error.
/// - `timeout_message` — user-visible error string for the timeout case.
///
/// Returns `Ok(R)` on success and a typed `CapabilityCallError` on failure.
#[allow(clippy::too_many_arguments)]
pub(super) async fn timed_capability_call<R, Fut, SizeFn>(
    pool: &UpstreamPool,
    upstream_name: &str,
    capability: UpstreamCapability,
    event: UpstreamRequestLog<'_>,
    start: Instant,
    rpc_future: Fut,
    size_fn: SizeFn,
    subject: Option<&str>,
    error_message_fn: impl Fn(&rmcp::ServiceError) -> String,
    timeout_message: String,
) -> Result<R, CapabilityCallError>
where
    R: 'static,
    Fut: Future<Output = Result<R, rmcp::ServiceError>>,
    SizeFn: Fn(&R) -> usize,
{
    timed_capability_call_with_timeout(
        pool,
        pool.request_timeout,
        upstream_name,
        capability,
        event,
        start,
        rpc_future,
        size_fn,
        subject,
        error_message_fn,
        timeout_message,
        None,
    )
    .await
}

/// Variant of [`timed_capability_call`] for surfaces with a stricter local
/// budget than the general upstream request timeout.
#[allow(clippy::too_many_arguments)]
pub(super) async fn timed_capability_call_with_timeout<R, Fut, SizeFn>(
    pool: &UpstreamPool,
    request_timeout: Duration,
    upstream_name: &str,
    capability: UpstreamCapability,
    event: UpstreamRequestLog<'_>,
    start: Instant,
    rpc_future: Fut,
    size_fn: SizeFn,
    subject: Option<&str>,
    error_message_fn: impl Fn(&rmcp::ServiceError) -> String,
    timeout_message: String,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<R, CapabilityCallError>
where
    R: 'static,
    Fut: Future<Output = Result<R, rmcp::ServiceError>>,
    SizeFn: Fn(&R) -> usize,
{
    // Keep the generic RPC future off Tokio's worker stack. This wrapper is
    // instantiated for every capability and can otherwise make connection
    // probes overflow the default worker stack in debug builds.
    Box::pin(timed_capability_call_with_timeout_and_limit(
        pool,
        request_timeout,
        upstream_name,
        capability,
        event,
        start,
        rpc_future,
        size_fn,
        subject,
        error_message_fn,
        timeout_message,
        cancel,
        max_response_bytes(),
        None,
    ))
    .await
}

/// Task admission retains the usual budget and telemetry, while distinguishing
/// a timeout before enqueue from a dispatched upstream request timing out.
#[allow(clippy::too_many_arguments)]
pub(super) async fn timed_task_call<R, Fut, SizeFn>(
    pool: &UpstreamPool,
    request_timeout: Duration,
    upstream_name: &str,
    capability: UpstreamCapability,
    event: UpstreamRequestLog<'_>,
    start: Instant,
    rpc_future: Fut,
    size_fn: SizeFn,
    subject: Option<&str>,
    error_message_fn: impl Fn(&rmcp::ServiceError) -> String,
    timeout_message: String,
    cancel: Option<&tokio_util::sync::CancellationToken>,
    dispatched: &std::sync::atomic::AtomicBool,
) -> Result<R, CapabilityCallError>
where
    R: 'static,
    Fut: Future<Output = Result<R, rmcp::ServiceError>>,
    SizeFn: Fn(&R) -> usize,
{
    Box::pin(timed_capability_call_with_timeout_and_limit(
        pool,
        request_timeout,
        upstream_name,
        capability,
        event,
        start,
        rpc_future,
        size_fn,
        subject,
        error_message_fn,
        timeout_message,
        cancel,
        max_response_bytes(),
        Some(dispatched),
    ))
    .await
}

/// Capability call with an explicit serialized-response limit. This exists for
/// SEP-2640 resource reads, whose base64 wire representation requires more
/// headroom than ordinary upstream calls while retaining a 16 MiB raw limit.
#[allow(clippy::too_many_arguments)]
pub(super) async fn timed_capability_call_with_response_limit<R, Fut, SizeFn>(
    pool: &UpstreamPool,
    upstream_name: &str,
    capability: UpstreamCapability,
    event: UpstreamRequestLog<'_>,
    start: Instant,
    rpc_future: Fut,
    size_fn: SizeFn,
    subject: Option<&str>,
    error_message_fn: impl Fn(&rmcp::ServiceError) -> String,
    timeout_message: String,
    response_limit: usize,
) -> Result<R, CapabilityCallError>
where
    R: 'static,
    Fut: Future<Output = Result<R, rmcp::ServiceError>>,
    SizeFn: Fn(&R) -> usize,
{
    // Match the ordinary-capability path above: Skills payloads make this
    // instantiation especially large in debug builds.
    Box::pin(timed_capability_call_with_timeout_and_limit(
        pool,
        pool.request_timeout,
        upstream_name,
        capability,
        event,
        start,
        rpc_future,
        size_fn,
        subject,
        error_message_fn,
        timeout_message,
        None,
        response_limit,
        None,
    ))
    .await
}

#[allow(clippy::too_many_arguments)]
async fn timed_capability_call_with_timeout_and_limit<R, Fut, SizeFn>(
    pool: &UpstreamPool,
    request_timeout: Duration,
    upstream_name: &str,
    capability: UpstreamCapability,
    event: UpstreamRequestLog<'_>,
    start: Instant,
    rpc_future: Fut,
    size_fn: SizeFn,
    subject: Option<&str>,
    error_message_fn: impl Fn(&rmcp::ServiceError) -> String,
    timeout_message: String,
    cancel: Option<&tokio_util::sync::CancellationToken>,
    response_limit: usize,
    dispatched: Option<&std::sync::atomic::AtomicBool>,
) -> Result<R, CapabilityCallError>
where
    R: 'static,
    Fut: Future<Output = Result<R, rmcp::ServiceError>>,
    SizeFn: Fn(&R) -> usize,
{
    // Read before RPC_FUTURE is first polled, so before its request is sent:
    // a 429 is recorded only if the upstream was not replaced since.
    let hold_epoch = pool.rate_limit_holds.epoch(upstream_name);
    // Enforce one wall-clock budget across peer acquisition, bulkhead wait, and
    // the RPC itself. Waiting for a permit must not extend the configured
    // upstream timeout, and queue pressure must not poison connection health.
    // A Code Mode run has a time limit of its own, which ends the wait too. Its
    // calls get their whole timeout once they have a permit: with more runs than
    // permits, a call that waited was sent with little of it left and cut off
    // while it ran.
    let in_run = labby_codemode::in_code_mode_run();
    let gate_remaining = request_timeout.saturating_sub(start.elapsed());
    if gate_remaining.is_zero() {
        log_upstream_request_error(
            event,
            start.elapsed().as_millis(),
            "queue_saturated",
            None,
            None,
            None,
        );
        record_usage_call(
            pool,
            event,
            subject,
            "queue_saturated",
            start.elapsed().as_millis(),
        );
        return Err(CapabilityCallError::QueueSaturated {
            message: format!(
                "upstream `{upstream_name}` concurrency queue exhausted the request timeout"
            ),
        });
    }
    // Queueing behind the bulkhead is the one place a caller can wait without
    // the upstream having been contacted yet, so honour cancellation here too
    // — the relay path already does (`RelayPermitOutcome::Cancelled`). Nothing
    // needs telling upstream: no request has been sent.
    let waiting = Instant::now();
    let permit_wait = tokio::time::timeout(
        if in_run {
            Duration::MAX
        } else {
            gate_remaining
        },
        pool.acquire_upstream_call_permit_observed(upstream_name),
    );
    let permit_outcome = match cancel {
        Some(token) => tokio::select! {
            biased;
            () = token.cancelled() => {
                log_upstream_request_cancelled(event, start.elapsed().as_millis(), "cancelled");
                record_usage_call(pool, event, subject, "cancelled", start.elapsed().as_millis());
                return Err(CapabilityCallError::Cancelled {
                    message: format!(
                        "caller cancelled the `{upstream_name}` request while queued"
                    ),
                });
            }
            outcome = permit_wait => outcome,
        },
        None => permit_wait.await,
    };
    let acquired = match permit_outcome {
        Ok(Ok(acquired)) => acquired,
        Ok(Err(error)) => {
            // The per-upstream concurrency gate itself failed (semaphore
            // closed). Emit the same telemetry as the sibling saturation
            // branches and surface it as `queue_saturated` — the caller-facing
            // fact is identical: the local concurrency gate, not the upstream,
            // refused the call.
            log_upstream_request_error(
                event,
                start.elapsed().as_millis(),
                "queue_saturated",
                Some(&error),
                None,
                None,
            );
            record_usage_call(
                pool,
                event,
                subject,
                "queue_saturated",
                start.elapsed().as_millis(),
            );
            return Err(CapabilityCallError::QueueSaturated {
                message: format!(
                    "upstream `{upstream_name}` concurrency gate unavailable: {error}"
                ),
            });
        }
        Err(_) => {
            log_upstream_request_error(
                event,
                start.elapsed().as_millis(),
                "queue_saturated",
                None,
                None,
                None,
            );
            record_usage_call(
                pool,
                event,
                subject,
                "queue_saturated",
                start.elapsed().as_millis(),
            );
            return Err(CapabilityCallError::QueueSaturated {
                message: format!("upstream `{upstream_name}` concurrency queue timed out"),
            });
        }
    };

    let start = if in_run {
        start + waiting.elapsed()
    } else {
        start
    };
    let outcome = poll_rpc_after_admission(
        pool,
        acquired,
        request_timeout,
        upstream_name,
        event,
        start,
        rpc_future,
        subject,
        cancel,
    )
    .await?;
    if matches!(outcome, RawCallOutcome::Timeout)
        && dispatched.is_some_and(|flag| !flag.load(std::sync::atomic::Ordering::SeqCst))
    {
        // Task definition/durable checks can wait after bulkhead admission.
        // A deadline before RMCP enqueue is local pressure, not peer failure.
        return Err(queued_permit_deadline_error(pool, event, start, upstream_name, subject).await);
    }
    match outcome {
        RawCallOutcome::Ok(result) => {
            let response_size = size_fn(&result);
            let max_bytes = response_limit;
            if response_size > max_bytes {
                // The peer returned a complete, valid response. Rejecting it at
                // the gateway policy boundary must not mark the connection down.
                if subject.is_none() {
                    pool.record_success_for(upstream_name, capability).await;
                }
                log_upstream_request_error(
                    event,
                    start.elapsed().as_millis(),
                    "response_too_large",
                    None,
                    Some(response_size),
                    Some(max_bytes),
                );
                record_usage_call_with_response(
                    pool,
                    event,
                    subject,
                    "response_too_large",
                    start.elapsed().as_millis(),
                    Some(response_size),
                );
                return Err(CapabilityCallError::ResponseTooLarge {
                    message: format!(
                        "upstream response too large ({response_size} bytes, max {max_bytes})"
                    ),
                });
            }
            if subject.is_none() {
                pool.record_success_for(upstream_name, capability).await;
            }
            log_upstream_request_finish(event, start.elapsed().as_millis(), Some(response_size));
            record_usage_call_with_response(
                pool,
                event,
                subject,
                "ok",
                start.elapsed().as_millis(),
                Some(response_size),
            );
            Ok(result)
        }
        RawCallOutcome::UpstreamError(error) => {
            // Bound upstream-authored error payloads (JSON-RPC message + data)
            // before they reach `error_message_fn`, dispatch logs, or the
            // retained error enum — an upstream must not be able to push a
            // multi-MB error body through the gateway's error plumbing.
            // Keep the upstream's own JSON-RPC error for faithful proxying;
            // everything logged or stored below uses the bounded copy.
            let passthrough = upstream_error_passthrough(&error);
            let error = bound_upstream_service_error(error);
            let message = labby_runtime::agent_error::sanitize_error_text(
                &error_message_fn(&error),
                UPSTREAM_ERROR_MESSAGE_CAP_CHARS,
            );
            // The connection is kept (see the health check below); new connects
            // wait until the upstream's limit has had time to end.
            pool.hold_after_service_error(upstream_name, subject, &error, &message, hold_epoch);
            if service_error_affects_connection_health(&error) {
                if subject.is_none() {
                    pool.record_failure_for(upstream_name, capability, message.clone())
                        .await;
                }
                if let Some(subj) = subject {
                    pool.evict_subject_connection(upstream_name, subj).await;
                }
            } else {
                // A valid MCP error response confirms the connection is alive.
                if subject.is_none() {
                    pool.record_success_for(upstream_name, capability).await;
                }
            }
            log_upstream_request_error(
                event,
                start.elapsed().as_millis(),
                "upstream_error",
                Some(&error),
                None,
                None,
            );
            record_usage_call(
                pool,
                event,
                subject,
                "upstream_error",
                start.elapsed().as_millis(),
            );
            Err(capability_error_with_passthrough(
                passthrough,
                error,
                message,
            ))
        }
        RawCallOutcome::Timeout => {
            if subject.is_none() {
                pool.record_failure_for(upstream_name, capability, timeout_message.clone())
                    .await;
            }
            if let Some(subj) = subject {
                pool.evict_subject_connection(upstream_name, subj).await;
            }
            log_upstream_request_error(
                event,
                start.elapsed().as_millis(),
                "timeout",
                None,
                None,
                None,
            );
            record_usage_call(pool, event, subject, "timeout", start.elapsed().as_millis());
            Err(CapabilityCallError::Timeout {
                message: timeout_message,
            })
        }
        RawCallOutcome::Cancelled => {
            // No circuit-breaker failure and no eviction: the caller withdrew,
            // the upstream did nothing wrong, and the connection is still good.
            // Recording this as a failure would let a client that disconnects
            // repeatedly quarantine a perfectly healthy upstream.
            //
            // This is only safe because the HTTP transport backstop is derived
            // to exceed the upstream deadline (`LabConfig::http_request_timeout`),
            // so a genuinely wedged upstream still trips the breaker via
            // `Timeout` before any caller's transport gives up. A fixed
            // transport cap *below* the upstream deadline — the bug this change
            // followed — would make every caller withdraw first and blind the
            // breaker entirely. Pinned by
            // `http_request_timeout_never_undercuts_configured_upstream_deadlines`.
            log_upstream_request_cancelled(event, start.elapsed().as_millis(), "cancelled");
            record_usage_call(
                pool,
                event,
                subject,
                "cancelled",
                start.elapsed().as_millis(),
            );
            Err(CapabilityCallError::Cancelled {
                message: format!("caller cancelled the `{upstream_name}` request"),
            })
        }
    }
}

/// String-error form of [`timed_capability_call`].
///
/// Accepted debt: the non-Code-Mode gateway surfaces (tool/prompt/resource/
/// completion proxying) historically expose `Result<_, String>` and are
/// intentionally string-preserving. This wrapper is the single place that
/// collapses the typed [`CapabilityCallError`] into that string form so call
/// sites do not each repeat `.map_err(|error| error.to_string())`. New
/// consumers that need the failure *class* (Code Mode does) must call
/// [`timed_capability_call`] directly instead of stringifying.
#[allow(clippy::too_many_arguments)]
pub(super) async fn timed_capability_call_str<R, Fut, SizeFn>(
    pool: &UpstreamPool,
    upstream_name: &str,
    capability: UpstreamCapability,
    event: UpstreamRequestLog<'_>,
    start: Instant,
    rpc_future: Fut,
    size_fn: SizeFn,
    subject: Option<&str>,
    error_message_fn: impl Fn(&rmcp::ServiceError) -> String,
    timeout_message: String,
) -> Result<R, String>
where
    R: 'static,
    Fut: Future<Output = Result<R, rmcp::ServiceError>>,
    SizeFn: Fn(&R) -> usize,
{
    timed_capability_call(
        pool,
        upstream_name,
        capability,
        event,
        start,
        rpc_future,
        size_fn,
        subject,
        error_message_fn,
        timeout_message,
    )
    .await
    .map_err(|error| error.to_string())
}

#[cfg(test)]
// `panic!` is how tests assert; `panic = "warn"` targets production paths.
#[allow(clippy::panic)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use labby_runtime::agent_error::SANITIZE_TRUNCATION_MARKER;
    use rmcp::model::{ErrorCode, ErrorData};

    use super::*;
    use crate::upstream::pool::entries::healthy_in_process_entry;

    fn transport_error(text: &str) -> rmcp::ServiceError {
        rmcp::ServiceError::TransportSend(rmcp::transport::DynamicTransportError::from_parts(
            "test",
            std::any::TypeId::of::<()>(),
            Box::new(std::io::Error::other(text.to_owned())),
        ))
    }

    #[test]
    fn a_429_keeps_the_connection_but_other_transport_failures_do_not() {
        let limited = transport_error("unexpected server response: HTTP 429 Too Many Requests");
        assert!(service_error_is_rate_limit(&limited));
        assert!(!service_error_affects_connection_health(&limited));

        let down = transport_error("unexpected server response: HTTP 503 Service Unavailable");
        assert!(!service_error_is_rate_limit(&down));
        assert!(service_error_affects_connection_health(&down));

        // A Unix-socket transport error quotes the response body; a 500 whose
        // body mentions a 429 is still a broken upstream.
        let quoted = transport_error(
            "unexpected server response: HTTP 500 Internal Server Error: backend said HTTP 429",
        );
        assert!(!service_error_is_rate_limit(&quoted));
        assert!(service_error_affects_connection_health(&quoted));

        // An upstream's own MCP error that mentions 429 is not the transport's 429.
        let written = rmcp::ServiceError::McpError(ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            "HTTP 429 Too Many Requests",
            None,
        ));
        assert!(!service_error_is_rate_limit(&written));
    }

    #[tokio::test]
    async fn permit_observation_remembers_that_admission_queued() {
        let pool = Arc::new(UpstreamPool::new());
        let mut held = Vec::new();
        for _ in 0..pool.call_concurrency {
            held.push(pool.acquire_upstream_call_permit("fixture").await.unwrap());
        }
        let waiting = pool.acquire_upstream_call_permit_observed("fixture");
        tokio::pin!(waiting);
        assert!(matches!(
            futures::poll!(waiting.as_mut()),
            std::task::Poll::Pending
        ));
        drop(held.pop());
        let acquired = waiting.await.unwrap();
        assert!(acquired.queued);
    }

    #[test]
    fn queued_deadline_exhaustion_is_pre_dispatch_saturation() {
        assert!(queued_permit_expired_before_dispatch(true, Duration::ZERO));
        assert!(!queued_permit_expired_before_dispatch(
            false,
            Duration::ZERO
        ));
        assert!(!queued_permit_expired_before_dispatch(
            true,
            Duration::from_nanos(1)
        ));
    }

    #[tokio::test]
    async fn queued_deadline_tie_never_polls_rpc_or_poisons_health() {
        let pool = UpstreamPool::new().with_upstream_call_concurrency(1);
        let upstream_name: Arc<str> = Arc::from("fixture");
        pool.catalog.write().await.insert(
            upstream_name.to_string(),
            healthy_in_process_entry(Arc::clone(&upstream_name), HashMap::new()),
        );
        let permit = pool
            .acquire_upstream_call_permit("fixture")
            .await
            .expect("fixture permit");
        let rpc_polled = Arc::new(AtomicBool::new(false));
        let rpc_polled_for_future = Arc::clone(&rpc_polled);
        let rpc = std::future::poll_fn(move |_| {
            rpc_polled_for_future.store(true, Ordering::SeqCst);
            std::task::Poll::<Result<(), rmcp::ServiceError>>::Pending
        });

        let result = poll_rpc_after_admission(
            &pool,
            super::super::AcquiredUpstreamCallPermit {
                permit,
                queued: true,
            },
            Duration::ZERO,
            "fixture",
            UpstreamRequestLog::tool("fixture", "forge", false),
            Instant::now(),
            rpc,
            None,
            None,
        )
        .await;

        assert!(matches!(
            result,
            Err(CapabilityCallError::QueueSaturated { .. })
        ));
        assert!(!rpc_polled.load(Ordering::SeqCst));
        let status = pool.upstream_status().await;
        assert_eq!(status.len(), 1);
        assert!(matches!(
            status[0].1,
            crate::upstream::types::UpstreamHealth::Healthy
        ));
    }

    #[tokio::test]
    async fn a_code_mode_call_that_waited_for_a_permit_keeps_its_whole_timeout() {
        let pool = Arc::new(UpstreamPool::new().with_upstream_call_concurrency(1));
        let call = || async {
            let held = pool.acquire_upstream_call_permit("fixture").await.unwrap();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                drop(held);
            });
            timed_capability_call_with_timeout(
                &pool,
                Duration::from_millis(200),
                "fixture",
                UpstreamCapability::Tools,
                UpstreamRequestLog::tool("fixture", "forge", false),
                Instant::now(),
                async {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    Ok::<_, rmcp::ServiceError>(7)
                },
                |_| 0,
                None,
                |error| error.to_string(),
                "timed out".to_owned(),
                None,
            )
            .await
        };
        assert!(matches!(
            call().await,
            Err(CapabilityCallError::QueueSaturated { .. })
        ));
        let in_a_run = labby_codemode::holding_runner(call()).await;
        assert_eq!(in_a_run.ok(), Some(7));

        // The run's own time limit ends the wait, and nothing was sent.
        let _held = pool.acquire_upstream_call_permit("fixture").await.unwrap();
        let sent = AtomicBool::new(false);
        let waiting = labby_codemode::holding_runner(timed_capability_call_with_timeout(
            &pool,
            Duration::from_millis(50),
            "fixture",
            UpstreamCapability::Tools,
            UpstreamRequestLog::tool("fixture", "forge", false),
            Instant::now(),
            async {
                sent.store(true, Ordering::SeqCst);
                Ok::<_, rmcp::ServiceError>(7)
            },
            |_| 0,
            None,
            |error| error.to_string(),
            "timed out".to_owned(),
            None,
        ));
        let run = tokio::time::timeout(Duration::from_millis(200), waiting).await;
        assert!(run.is_err(), "it waits past its own timeout");
        assert!(!sent.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn subject_scoped_timeout_does_not_poison_global_capability_health() {
        let pool = UpstreamPool::new().with_upstream_call_concurrency(1);
        let upstream_name: Arc<str> = Arc::from("fixture");
        pool.catalog.write().await.insert(
            upstream_name.to_string(),
            healthy_in_process_entry(Arc::clone(&upstream_name), HashMap::new()),
        );

        // Test the dispatched RPC timeout, not whether a busy host can create
        // and acquire the semaphore within one real millisecond. Paused Tokio
        // time advances the pending RPC deadline without a wall-clock sleep.
        let result = timed_capability_call_with_timeout(
            &pool,
            Duration::from_secs(30),
            "fixture",
            UpstreamCapability::Resources,
            UpstreamRequestLog::resources_list("fixture", true),
            Instant::now(),
            std::future::pending::<Result<(), rmcp::ServiceError>>(),
            |_| 0,
            Some("alice"),
            |error| error.to_string(),
            "subject timeout".to_string(),
            None,
        )
        .await;

        assert!(matches!(result, Err(CapabilityCallError::Timeout { .. })));
        assert!(matches!(
            pool.upstream_capability_health("fixture", UpstreamCapability::Resources)
                .await,
            Some(crate::upstream::types::UpstreamHealth::Healthy)
        ));
    }

    #[test]
    fn bound_upstream_error_data_caps_multi_mb_message_and_data() {
        let huge = "x".repeat(3 * 1024 * 1024);
        let error = rmcp::ServiceError::McpError(ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            huge.clone(),
            Some(serde_json::json!({ "detail": huge })),
        ));

        let rmcp::ServiceError::McpError(data) = bound_upstream_service_error(error) else {
            panic!("McpError variant must be preserved");
        };

        assert!(
            data.message.chars().count()
                <= UPSTREAM_ERROR_MESSAGE_CAP_CHARS + SANITIZE_TRUNCATION_MARKER.len(),
            "message must be bounded, got {} chars",
            data.message.chars().count()
        );
        assert!(data.message.ends_with(SANITIZE_TRUNCATION_MARKER));
        let serialized_data =
            serde_json::to_vec(&data.data).expect("bounded data payload serializes");
        assert!(
            serialized_data.len() <= UPSTREAM_ERROR_DATA_CAP_BYTES,
            "data payload must be bounded, got {} bytes",
            serialized_data.len()
        );
        // What surfaces/logs actually interpolate — the full `Display` — is
        // bounded too (message + data both flow through `ErrorData::fmt`).
        let display = rmcp::ServiceError::McpError(data).to_string();
        assert!(
            display.len() < 16 * 1024,
            "stringified error must be bounded, got {} bytes",
            display.len()
        );
    }

    #[test]
    fn bound_upstream_error_data_preserves_the_classification_kind() {
        // `redact_trace_value` replaces an over-cap payload wholesale, so the
        // `kind` hint the Code Mode classifier reads must be carried across
        // explicitly — otherwise an over-cap `unknown_action` silently degrades
        // to the ErrorCode-derived kind and the agent gets the wrong recovery.
        let huge_valid_actions: Vec<String> =
            (0..500).map(|i| format!("service.action_{i}")).collect();
        let error = rmcp::ServiceError::McpError(ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            "unknown action `service.typo`",
            Some(serde_json::json!({
                "kind": "unknown_action",
                "valid": huge_valid_actions,
            })),
        ));

        let rmcp::ServiceError::McpError(data) = bound_upstream_service_error(error) else {
            panic!("McpError variant must be preserved");
        };

        let serialized_data =
            serde_json::to_vec(&data.data).expect("bounded data payload serializes");
        assert!(
            serialized_data.len() <= UPSTREAM_ERROR_DATA_CAP_BYTES,
            "payload must still be bounded, got {} bytes",
            serialized_data.len()
        );
        assert_eq!(
            data.data
                .as_ref()
                .and_then(|value| value.get("kind"))
                .and_then(Value::as_str),
            Some("unknown_action"),
            "the classification kind must survive the size bound"
        );
    }

    #[test]
    fn over_cap_mcp_error_kind_does_not_reintroduce_credentials() {
        let data = ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            "denied",
            Some(serde_json::json!({
                "kind": "Bearer secret-kind-regression", "payload": "x".repeat(10_000),
            })),
        );
        let bounded = bound_upstream_error_data(data);
        assert!(
            !bounded
                .data
                .unwrap()
                .to_string()
                .contains("secret-kind-regression")
        );
    }

    #[test]
    fn small_many_field_mcp_error_retains_the_classification_kind() {
        let mut payload = serde_json::Map::new();
        for index in 0..70 {
            payload.insert(format!("a{index:02}"), serde_json::json!(index));
        }
        payload.insert("kind".into(), serde_json::json!("unknown_action"));
        assert!(serde_json::to_vec(&payload).unwrap().len() < UPSTREAM_ERROR_DATA_CAP_BYTES);
        let bounded = bound_upstream_error_data(ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            "bad action",
            Some(Value::Object(payload)),
        ));
        assert_eq!(bounded.data.unwrap()["kind"], "unknown_action");
    }

    #[test]
    fn under_cap_error_metadata_preserves_all_collection_entries() {
        let mut fields = serde_json::Map::new();
        for index in 0..70 {
            fields.insert(format!("f{index}"), serde_json::json!(index));
        }
        let payload = serde_json::json!({
            "fields": fields, "items": (0..70).collect::<Vec<_>>(),
            "access_token": "private-collection-regression",
        });
        assert!(serde_json::to_vec(&payload).unwrap().len() < UPSTREAM_ERROR_DATA_CAP_BYTES);
        let bounded = bound_upstream_error_data(ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            "invalid",
            Some(payload.clone()),
        ))
        .data
        .unwrap();
        assert_eq!(bounded["fields"], payload["fields"]);
        assert_eq!(bounded["items"], payload["items"]);
        assert_ne!(bounded["access_token"], payload["access_token"]);
    }

    #[test]
    fn under_cap_error_metadata_preserves_long_diagnostics() {
        let diagnostic = format!("{}diagnostic-tail", "x".repeat(700));
        let payload = serde_json::json!({
            "diagnostic": diagnostic, "detail": "Bearer private-long-regression",
        });
        assert!(serde_json::to_vec(&payload).unwrap().len() < UPSTREAM_ERROR_DATA_CAP_BYTES);
        let bounded = bound_upstream_error_data(ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            "invalid",
            Some(payload.clone()),
        ))
        .data
        .unwrap();
        assert_eq!(bounded["diagnostic"], payload["diagnostic"]);
        assert!(!bounded.to_string().contains("private-long-regression"));
    }

    #[test]
    fn small_mcp_error_data_credentials_are_redacted() {
        let data = ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            "denied",
            Some(serde_json::json!({
                "kind": "forbidden", "code": 42, "access_token": "opaque-regression-secret",
            })),
        );
        let bounded = bound_upstream_error_data(data);
        let payload = bounded.data.expect("retain structured metadata");
        assert_eq!(payload["kind"], "forbidden");
        assert_eq!(payload["code"], 42);
        assert_ne!(payload["access_token"], "opaque-regression-secret");
    }

    #[test]
    fn short_mcp_error_credentials_are_redacted() {
        let error = rmcp::ServiceError::McpError(ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            "Authorization: Bearer secret-token-for-regression",
            None,
        ));
        assert!(!bounded_service_error_text(&error).contains("secret-token-for-regression"));
        let rmcp::ServiceError::McpError(data) = bound_upstream_service_error(error) else {
            panic!("preserve MCP error");
        };
        assert!(!data.message.contains("secret-token-for-regression"));
    }

    #[test]
    fn bound_upstream_error_data_leaves_small_payloads_unchanged() {
        let payload = serde_json::json!({
            "kind": "forbidden",
            "required_scopes": ["example:write"],
        });
        let error = rmcp::ServiceError::McpError(ErrorData::new(
            ErrorCode::INTERNAL_ERROR,
            "forbidden: requires scope: example:write",
            Some(payload.clone()),
        ));

        let rmcp::ServiceError::McpError(data) = bound_upstream_service_error(error) else {
            panic!("McpError variant must be preserved");
        };

        assert_eq!(data.message, "forbidden: requires scope: example:write");
        assert_eq!(data.data, Some(payload));
    }

    #[test]
    fn bound_upstream_service_error_passes_non_mcp_errors_through() {
        let bounded = bound_upstream_service_error(rmcp::ServiceError::TransportClosed);
        assert!(matches!(bounded, rmcp::ServiceError::TransportClosed));
    }
}

#[cfg(test)]
#[path = "rpc_receipt_tests.rs"]
mod rpc_receipt_tests;
