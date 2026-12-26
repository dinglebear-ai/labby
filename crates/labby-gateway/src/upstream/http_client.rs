//! HTTP client wrapper that enforces a maximum response body size at the
//! [`StreamableHttpClient`] trait layer, BEFORE deserialization.
//!
//! Background — the gateway proxies upstream MCP servers over HTTP via
//! rmcp's `StreamableHttpClientTransport`. Without a body cap, a hostile or
//! buggy upstream can return a multi-GB response that OOMs the gateway
//! before the post-hoc size checks in `pool/tools_call.rs`,
//! `pool/resources_read.rs`, and `pool/prompts_get.rs` ever fire. This
//! wrapper inserts the cap at the transport layer.
//!
//! Cap semantics:
//! - `post_message` → `Json(_, _)`: cumulative cap on the buffered body.
//! - `post_message` → `Sse(_, _)`: PER-EVENT cap (not cumulative), so
//!   long-lived legitimate SSE subscriptions are not disconnected.
//! - `get_stream`: PER-EVENT cap (not cumulative).
//! - Session headers and deletion are forwarded for legacy upstream lifecycle
//!   compatibility. Labby's downstream MCP endpoint remains stateless.
//!
//! The cap applies to DECODED bytes — reqwest auto-decodes
//! `Content-Encoding: gzip|br|zstd` by default, and `bytes_stream()` yields
//! decoded chunks. A 1 KB gzip-bomb expanding to 50 MB therefore trips the
//! cap correctly.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use futures::StreamExt;
use futures::stream::BoxStream;
use reqwest::header::{ACCEPT, HeaderName, HeaderValue, WWW_AUTHENTICATE};
use rmcp::model::{ClientJsonRpcMessage, JsonRpcMessage, ServerJsonRpcMessage};
use rmcp::transport::common::http_header::{
    BASE64_HEADER_PREFIX, BASE64_HEADER_SUFFIX, EVENT_STREAM_MIME_TYPE, HEADER_LAST_EVENT_ID,
    HEADER_MCP_METHOD, HEADER_MCP_NAME, HEADER_SESSION_ID, JSON_MIME_TYPE,
};
use rmcp::transport::streamable_http_client::{
    AuthRequiredError, InsufficientScopeError, SseError, StreamableHttpClient, StreamableHttpError,
    StreamableHttpPostResponse,
};
use sse_stream::{Sse, SseStream};

mod response_budget;
use response_budget::{
    AGGREGATE_RESPONSE_BUDGET_BYTES, ResponseBudgets, ResponseClass, ResponseReservation,
};

// Re-implement the SDK's small reserved-header and OAuth-scope helpers locally
// so the body-capped adapter can stay transport-compatible without forking rmcp.
const RESERVED_HEADERS: &[&str] = &[
    "accept",
    HEADER_SESSION_ID,
    HEADER_MCP_METHOD, // allowed through; the adapter overwrites it from the body
    HEADER_MCP_NAME,   // allowed through; the adapter overwrites it from the body
    "MCP-Protocol-Version", // allowed through; worker injects post-init
    HEADER_LAST_EVENT_ID,
];

fn validate_custom_header(name: &HeaderName) -> Result<(), String> {
    if RESERVED_HEADERS
        .iter()
        .any(|&r| name.as_str().eq_ignore_ascii_case(r))
    {
        if name.as_str().eq_ignore_ascii_case("MCP-Protocol-Version")
            || name.as_str().eq_ignore_ascii_case(HEADER_MCP_METHOD)
            || name.as_str().eq_ignore_ascii_case(HEADER_MCP_NAME)
        {
            return Ok(());
        }
        return Err(name.to_string());
    }
    Ok(())
}

/// Every `WWW-Authenticate` field, in order, joined with `", "`.
///
/// `HeaderMap::get` returns only the first field, so a proxy's `Basic`
/// challenge ahead of the server's `Bearer` challenge would hide
/// `resource_metadata` and `scope`. A field that is not visible ASCII fails
/// the whole header rather than being skipped. Same contract as the helper in
/// modelcontextprotocol/rust-sdk#1418.
fn www_authenticate_header(
    headers: &reqwest::header::HeaderMap,
) -> Result<Option<String>, reqwest::header::ToStrError> {
    let mut values = headers.get_all(WWW_AUTHENTICATE).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    let mut combined = first.to_str()?.to_owned();
    for value in values {
        combined.push_str(", ");
        combined.push_str(value.to_str()?);
    }
    Ok(Some(combined))
}

/// The first `scope` of a `Bearer` challenge, across fields in order.
fn required_scope_from_fields(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get_all(WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(extract_scope_from_header)
}

fn extract_scope_from_header(header: &str) -> Option<String> {
    let (scheme, parameters) = header.trim().split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    for parameter in parameters.split(',') {
        let Some((name, raw_value)) = parameter.trim().split_once('=') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("scope") {
            continue;
        }
        let value = raw_value.trim();
        if let Some(quoted) = value.strip_prefix('"') {
            return quoted.find('"').map(|end| quoted[..end].to_string());
        }
        let end = value
            .find(|character: char| character == ';' || character.is_whitespace())
            .unwrap_or(value.len());
        if end != 0 {
            return Some(value[..end].to_string());
        }
    }
    None
}

/// Wraps a [`reqwest::Client`] and enforces a per-response decoded-body
/// size cap at the [`StreamableHttpClient`] trait layer.
#[derive(Clone)]
pub struct BodyCappedHttpClient {
    inner: reqwest::Client,
    max_bytes: usize,
    budgets: ResponseBudgets,
    scope_challenge_handler: Option<labby_auth::upstream::manager::OauthScopeChallengeHandler>,
}

/// Keep transport credentials and POST bodies on the configured origin.
///
/// Shared by pooled upstream connections and the protected-route proxy.
/// Operator-configured local upstreams remain valid. This policy prevents
/// redirects from changing that authority; it does not pin DNS resolution.
pub fn same_origin_redirect_policy() -> reqwest::redirect::Policy {
    const MAX_REDIRECTS: usize = 10;
    reqwest::redirect::Policy::custom(|attempt| {
        let preserves_body = matches!(
            attempt.status(),
            reqwest::StatusCode::TEMPORARY_REDIRECT | reqwest::StatusCode::PERMANENT_REDIRECT
        );
        let target = attempt.url();
        let same_origin = attempt
            .previous()
            .first()
            .is_some_and(|original| original.origin() == target.origin());
        if !preserves_body
            || !same_origin
            || !target.username().is_empty()
            || target.password().is_some()
        {
            attempt.stop()
        } else if attempt.previous().len() > MAX_REDIRECTS {
            attempt.error("upstream HTTP redirect limit exceeded")
        } else {
            attempt.follow()
        }
    })
}

const COMPATIBILITY_MARKER_SCAN_BYTES: usize = 8 * 1024;

/// A transport failure without the upstream's URL: a reconnecting caller is told
/// the reason, and may not know the address or a key in the query.
fn client_error(error: reqwest::Error) -> StreamableHttpError<reqwest::Error> {
    StreamableHttpError::Client(error.without_url())
}

fn sanitized_transport_error(status: reqwest::StatusCode, body: &[u8]) -> String {
    compatibility_marker(body).map_or_else(
        || format!("HTTP {status}"),
        |marker| format!("HTTP {status}: {marker}"),
    )
}

/// The delay-seconds form of a 429's `Retry-After`, as `; retry after N s` for
/// the pool's rate-limit hold to read. An HTTP-date or other value is dropped:
/// the hold then picks its own wait.
fn retry_after_suffix(headers: &reqwest::header::HeaderMap) -> String {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u32>().ok())
        .map_or_else(String::new, |secs| format!("; retry after {secs} s"))
}

/// Return the session or lifecycle hint an upstream error body carries, if any.
///
/// These hints mean reconnecting or renegotiating, not revising the request,
/// is the fix, so they stay transport failures for the lifecycle and
/// session-recovery classifiers downstream.
fn compatibility_marker(body: &[u8]) -> Option<&'static str> {
    // Compatibility hints are short protocol errors. Inspect only a bounded
    // prefix so a large upstream error cannot force a second body-sized
    // allocation merely to produce stable transport metadata.
    let prefix = &body[..body.len().min(COMPATIBILITY_MARKER_SCAN_BYTES)];
    let normalized = String::from_utf8_lossy(prefix).to_ascii_lowercase();
    [
        "unsupported mcp-protocol-version",
        "unsupported protocol version",
        "method not found",
        "method not supported",
        "unknown method",
        "missing session id",
        "no valid session id",
        "expect initialize request",
        "expected initialize request",
        "invalid request parameters",
    ]
    .into_iter()
    .find(|marker| normalized.contains(marker))
}

/// Char cap for the upstream's own explanation carried on a synthesized
/// request rejection. Downstream sanitization bounds it again.
const REQUEST_REJECTION_DETAIL_CAP_CHARS: usize = 512;

/// HTTP statuses with which an upstream refuses one request as malformed
/// while the connection itself stays usable.
fn is_request_rejection_status(status: reqwest::StatusCode) -> bool {
    matches!(
        status,
        reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNPROCESSABLE_ENTITY
    )
}

/// Turn an upstream's HTTP 400/422 answer to an ordinary request into a
/// JSON-RPC error for that request.
///
/// Without this, a rejection the caller can fix (for example tool arguments
/// that do not match the tool's input schema) surfaces as a transport failure:
/// agents see `network_error` and are told to retry unchanged, the circuit
/// breaker counts a caller mistake against the upstream, and subject-scoped
/// connections are evicted. Returning `invalid_params` instead classifies it
/// as `invalid_param`, keeps the connection healthy, and preserves the
/// upstream's own JSON-RPC error when it sent one without a usable `id`.
///
/// Lifecycle requests (`initialize`, `server/discover`), notifications, and
/// bodies carrying a session or lifecycle hint keep the transport-failure shape
/// that compatibility negotiation and session recovery depend on.
fn request_rejection_response(
    status: reqwest::StatusCode,
    content_type: Option<&str>,
    body: &[u8],
    expected_id: Option<&serde_json::Value>,
    is_ordinary_request: bool,
) -> Option<ServerJsonRpcMessage> {
    if !is_ordinary_request
        || !is_request_rejection_status(status)
        || compatibility_marker(body).is_some()
    {
        return None;
    }
    let id = expected_id
        .cloned()
        .and_then(|id| serde_json::from_value::<rmcp::model::RequestId>(id).ok())?;
    let json = content_type
        .is_some_and(|ct| ct.as_bytes().starts_with(JSON_MIME_TYPE.as_bytes()))
        .then(|| serde_json::from_slice::<serde_json::Value>(body).ok())
        .flatten();

    // A JSON-RPC error with a null or absent id answers the one request this
    // POST carried; keep the upstream's own code, message, and data.
    if let Some(value) = json.as_ref()
        && value.get("id").is_none_or(serde_json::Value::is_null)
        && let Ok(JsonRpcMessage::Error(error)) =
            serde_json::from_value::<ServerJsonRpcMessage>(value.clone())
    {
        return Some(JsonRpcMessage::error(error.error, Some(id)));
    }

    let mut message = format!("upstream rejected the request with HTTP {status}");
    if let Some(detail) = json.as_ref().and_then(upstream_rejection_detail) {
        message.push_str(": ");
        message.push_str(&detail);
    }
    message.push_str("; check the arguments against the input schema before retrying");
    Some(JsonRpcMessage::error(
        rmcp::model::ErrorData::invalid_params(
            message,
            Some(serde_json::json!({ "http_status": status.as_u16() })),
        ),
        Some(id),
    ))
}

/// Pull a short, sanitized explanation out of a structured (JSON) error body.
///
/// Only well-known message fields are read; raw or non-JSON bodies are never
/// echoed, because they may reflect credentials, signed URLs, or markup.
fn upstream_rejection_detail(value: &serde_json::Value) -> Option<String> {
    let text = value
        .pointer("/error/message")
        .and_then(serde_json::Value::as_str)
        .or_else(|| value.get("error").and_then(serde_json::Value::as_str))
        .or_else(|| value.get("message").and_then(serde_json::Value::as_str))
        .or_else(|| value.get("detail").and_then(serde_json::Value::as_str))?;
    let detail =
        labby_runtime::redact::sanitize_error_text(text.trim(), REQUEST_REJECTION_DETAIL_CAP_CHARS);
    (!detail.trim().is_empty()).then_some(detail)
}

fn effective_response_limit(max_bytes: usize) -> usize {
    max_bytes.min(AGGREGATE_RESPONSE_BUDGET_BYTES)
}

impl BodyCappedHttpClient {
    #[must_use]
    pub fn new(inner: reqwest::Client, max_bytes: usize) -> Self {
        let max_bytes = effective_response_limit(max_bytes);
        Self {
            inner,
            max_bytes,
            budgets: ResponseBudgets::unnamed(max_bytes),
            scope_challenge_handler: None,
        }
    }

    /// Charge responses to UPSTREAM's share of the response budgets, which all
    /// of that upstream's connections use together. Without a name the client
    /// has a share of its own.
    #[must_use]
    pub(crate) fn for_upstream(mut self, upstream: &str) -> Self {
        self.budgets = ResponseBudgets::for_upstream(upstream, self.max_bytes);
        self
    }

    /// Observe a subject-scoped insufficient-scope challenge without replaying a request.
    pub(crate) fn with_scope_challenge_handler(
        mut self,
        handler: labby_auth::upstream::manager::OauthScopeChallengeHandler,
    ) -> Self {
        self.scope_challenge_handler = Some(handler);
        self
    }

    fn observe_scope_challenge(&self, response: &reqwest::Response) {
        if response.status() != reqwest::StatusCode::FORBIDDEN {
            return;
        }
        if let Some(handler) = &self.scope_challenge_handler {
            for header in response.headers().get_all(WWW_AUTHENTICATE) {
                if let Some(scope) = header
                    .to_str()
                    .ok()
                    .and_then(labby_auth::upstream::manager::required_scope_from_challenge)
                {
                    handler(scope);
                }
            }
        }
    }

    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Read RESPONSE under the size cap, reserving its bytes as they arrive.
    /// The reservation is returned with the body, to be held while it is parsed.
    async fn read_reserved(
        &self,
        response: reqwest::Response,
        class: ResponseClass,
    ) -> Result<(Vec<u8>, ResponseReservation), StreamableHttpError<reqwest::Error>> {
        let mut reservation = self.budgets.reservation(class);
        let body = read_body_capped(response, self.max_bytes, &mut reservation).await?;
        Ok((body, reservation))
    }

    #[cfg(test)]
    fn with_response_budget(
        inner: reqwest::Client,
        max_bytes: usize,
        response_budget: Arc<tokio::sync::Semaphore>,
    ) -> Self {
        Self {
            inner,
            max_bytes,
            budgets: ResponseBudgets::fixed_for_tests(response_budget),
            scope_challenge_handler: None,
        }
    }
}

/// Apply `custom_headers` after validating them. Mirrors the helper in
/// rmcp's reqwest impl since `validate_custom_header` is public.
fn apply_custom_headers(
    mut builder: reqwest::RequestBuilder,
    custom_headers: HashMap<HeaderName, HeaderValue>,
) -> Result<reqwest::RequestBuilder, StreamableHttpError<reqwest::Error>> {
    for (name, value) in custom_headers {
        validate_custom_header(&name).map_err(StreamableHttpError::ReservedHeaderConflict)?;
        builder = builder.header(name, value);
    }
    Ok(builder)
}

fn jsonrpc_message_id(message: &impl serde::Serialize) -> Option<serde_json::Value> {
    serde_json::to_value(message).ok()?.get("id").cloned()
}

fn parse_json_rpc_error(
    body: &[u8],
    expected_id: Option<&serde_json::Value>,
    recorrelate_mismatched_id: bool,
) -> Option<ServerJsonRpcMessage> {
    let value = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let id_matches = value.get("id") == expected_id;
    let JsonRpcMessage::Error(error) =
        serde_json::from_value::<ServerJsonRpcMessage>(value).ok()?
    else {
        return None;
    };

    if id_matches {
        return Some(JsonRpcMessage::Error(error));
    }
    if !recorrelate_mismatched_id {
        return None;
    }

    let expected_id = expected_id
        .cloned()
        .and_then(|id| serde_json::from_value::<rmcp::model::RequestId>(id).ok())?;
    Some(JsonRpcMessage::error(error.error, Some(expected_id)))
}

/// Return the method header required by SEP-2243 from the JSON-RPC body.
///
/// The rmcp worker normally supplies this header for modern protocol
/// versions. Keep the adapter defensive because it is the final wire boundary
/// for both OAuth and non-OAuth upstream clients, and strict peers reject a
/// body/header mismatch before dispatching the request.
pub(super) fn jsonrpc_method_header(message: &ClientJsonRpcMessage) -> Option<HeaderValue> {
    let value = serde_json::to_value(message).ok()?;
    let method = value.get("method").and_then(serde_json::Value::as_str)?;
    HeaderValue::from_str(method).ok()
}

/// Return the SEP-2243 name header derived from the JSON-RPC body.
///
/// `Mcp-Name` is required for named methods such as `tools/call`. Deriving it
/// here, at the final wire boundary, keeps strict upstreams working even when
/// the SDK did not populate its negotiated custom-header map. Values use the
/// SEP-2243 Base64 sentinel when they cannot be represented safely as a plain
/// HTTP field value.
pub(super) fn jsonrpc_name_header(message: &ClientJsonRpcMessage) -> Option<HeaderValue> {
    let value = serde_json::to_value(message).ok()?;
    let method = value.get("method").and_then(serde_json::Value::as_str)?;
    let params = value.get("params")?;
    let key = match method {
        "tools/call" | "prompts/get" => "name",
        "resources/read" | "resources/subscribe" | "resources/unsubscribe" => "uri",
        "tasks/get" | "tasks/update" | "tasks/cancel" => "taskId",
        // SEP-3415: every named Events request except `events/list`.
        "events/poll" | "events/stream" | "events/subscribe" | "events/unsubscribe" => "name",
        _ => return None,
    };
    let raw = params.get(key).and_then(serde_json::Value::as_str)?;
    let requires_base64 = !raw.is_empty()
        && (matches!(raw.as_bytes().first(), Some(b' ' | b'\t'))
            || matches!(raw.as_bytes().last(), Some(b' ' | b'\t'))
            || raw
                .chars()
                .any(|ch| (ch as u32) < 0x20 || (ch as u32) > 0x7e)
            || (raw.starts_with(BASE64_HEADER_PREFIX) && raw.ends_with(BASE64_HEADER_SUFFIX)));
    let encoded = if requires_base64 {
        format!(
            "{BASE64_HEADER_PREFIX}{}{BASE64_HEADER_SUFFIX}",
            BASE64_STANDARD.encode(raw)
        )
    } else {
        raw.to_owned()
    };
    HeaderValue::from_str(&encoded).ok()
}

/// Read a reqwest response body fully into a `Vec<u8>` while enforcing
/// `max_bytes`. Checks `Content-Length` first for fast rejection, then
/// counts bytes as `bytes_stream()` yields chunks. Aborts the read the
/// moment the cumulative count exceeds `max_bytes`.
///
/// Returns `StreamableHttpError::UnexpectedServerResponse` with the
/// stable `response_too_large` prefix when the cap is exceeded.
async fn read_body_capped(
    response: reqwest::Response,
    max_bytes: usize,
    reservation: &mut ResponseReservation,
) -> Result<Vec<u8>, StreamableHttpError<reqwest::Error>> {
    let max_u64 = max_bytes as u64;
    // Pre-check Content-Length when present (fast reject for hostile upstreams
    // that declare oversized bodies up front).
    let declared = response.content_length();
    if let Some(cl) = declared
        && cl > max_u64
    {
        return Err(StreamableHttpError::UnexpectedServerResponse(Cow::Owned(
            format!("response_too_large: declared {cl} bytes, max {max_bytes}"),
        )));
    }
    // Only received bytes are reserved, so a declared length may size no more
    // than a small first allocation.
    let mut buf: Vec<u8> = Vec::with_capacity(initial_body_capacity(declared, max_bytes));
    let mut stream = response.bytes_stream();
    let mut count: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(client_error)?;
        count = count.saturating_add(chunk.len() as u64);
        if count > max_u64 {
            return Err(StreamableHttpError::UnexpectedServerResponse(Cow::Owned(
                format!("response_too_large: streamed {count} bytes, max {max_bytes}"),
            )));
        }
        reservation
            .grow_to(count as usize)
            .await
            .map_err(budget_error)?;
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn budget_error(error: CappedResponseBodyError) -> StreamableHttpError<reqwest::Error> {
    StreamableHttpError::UnexpectedServerResponse(Cow::Borrowed(match error {
        CappedResponseBodyError::BudgetExhausted => "response_budget_exhausted",
        _ => "response_budget_closed",
    }))
}

/// First allocation for a body of DECLARED bytes; it grows as bytes arrive.
fn initial_body_capacity(declared: Option<u64>, max_bytes: usize) -> usize {
    const MAX_INITIAL_CAPACITY: u64 = 64 * 1024;
    declared
        .unwrap_or(0)
        .min(MAX_INITIAL_CAPACITY)
        .min(max_bytes as u64) as usize
}

#[derive(Debug, thiserror::Error)]
pub enum CappedResponseBodyError {
    #[error("response_too_large: streamed {observed_bytes} bytes, max {max_bytes}")]
    TooLarge {
        observed_bytes: u64,
        max_bytes: usize,
    },
    #[error("upstream response read failed: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("response_budget_closed")]
    BudgetClosed,
    #[error("response_budget_exhausted")]
    BudgetExhausted,
    #[error("response decode failed: {0}")]
    Decode(String),
}

/// Read a non-MCP HTTP response with the same pre-materialization and global
/// aggregate memory bounds used by upstream MCP transports.
pub async fn read_response_body_capped(
    response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, CappedResponseBodyError> {
    let max_bytes = effective_response_limit(max_bytes);
    let mut reservation = ResponseBudgets::unnamed(max_bytes).reservation(ResponseClass::Call);
    if let Some(declared) = response.content_length()
        && declared > max_bytes as u64
    {
        return Err(CappedResponseBodyError::TooLarge {
            observed_bytes: declared,
            max_bytes,
        });
    }
    let mut bytes = Vec::with_capacity(initial_body_capacity(response.content_length(), max_bytes));
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(CappedResponseBodyError::TooLarge {
                observed_bytes: bytes.len().saturating_add(chunk.len()) as u64,
                max_bytes,
            });
        }
        reservation.grow_to(bytes.len() + chunk.len()).await?;
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Stream-error type for the per-event SSE body cap. `SseStream::from_byte_stream`
/// is generic over any `E: std::error::Error`, so we don't need to synthesize
/// a `reqwest::Error` — a dedicated enum that wraps reqwest errors AND our cap
/// breach is cleaner and surfaces the `response_too_large:` token via Display.
#[derive(Debug)]
pub enum CappedStreamError {
    Reqwest(reqwest::Error),
    Budget(CappedResponseBodyError),
    TooLarge { event_bytes: u64, max_bytes: usize },
}

impl std::fmt::Display for CappedStreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Keep the "upstream stream error:" prefix so log lines surface
            // that the failure came from inside the body-cap wrapper and
            // not bare reqwest. `source()` still chains to the inner error
            // for `{:#}` formatters.
            Self::Reqwest(e) => write!(f, "upstream stream error: {e}"),
            Self::Budget(error) => error.fmt(f),
            Self::TooLarge {
                event_bytes,
                max_bytes,
            } => write!(
                f,
                "response_too_large: single SSE event reached {event_bytes} bytes, max {max_bytes}"
            ),
        }
    }
}

impl std::error::Error for CappedStreamError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Reqwest(e) => Some(e),
            Self::Budget(error) => Some(error),
            Self::TooLarge { .. } => None,
        }
    }
}

/// Wrap an SSE byte stream so any SINGLE event exceeding `max_bytes`
/// produces a stream error. Bytes are counted per-event: the counter
/// resets to 0 immediately after each `"\n\n"` delimiter, and bytes
/// after the delimiter (within the same chunk) count toward the next
/// event. Cumulative bytes across many events are unconstrained —
/// legitimate long-lived subscriptions keep working.
///
/// Cross-chunk delimiters (chunk N ends `\n`, chunk N+1 starts `\n`)
/// are detected via the `prev_ended_with_lf` state.
fn per_event_capped_byte_stream(
    inner: impl futures::Stream<Item = reqwest::Result<bytes::Bytes>> + Send + 'static,
    max_bytes: usize,
) -> BoxStream<'static, Result<bytes::Bytes, CappedStreamError>> {
    use bytes::Bytes;
    let max_u64 = max_bytes as u64;
    // State: (running event-byte count, line-ending state across chunks).
    let stream = inner.scan(
        (0u64, EventBoundaryState::default()),
        move |state, chunk_res| {
            let res = match chunk_res {
                Ok(chunk) => match account_event_bytes(&chunk, state.0, state.1, max_u64) {
                    Ok((new_count, new_boundary_state)) => {
                        *state = (new_count, new_boundary_state);
                        Ok::<Bytes, _>(chunk)
                    }
                    Err(event_bytes) => {
                        *state = (0, EventBoundaryState::default());
                        Err(CappedStreamError::TooLarge {
                            event_bytes,
                            max_bytes,
                        })
                    }
                },
                Err(e) => Err(CappedStreamError::Reqwest(e)),
            };
            futures::future::ready(Some(res))
        },
    );
    stream.boxed()
}

/// Reserve only the stream's observed buffering high-water mark. Reserving
/// max_bytes at connection time lets a few idle SSE subscriptions monopolize
/// the shared budget and reject unrelated HTTP discovery/calls.
///
/// Keep the high-water reservation until drop: the downstream SSE parser may
/// retain allocation capacity after delivering an event. Growth is admitted
/// before giving another chunk to that parser; per-event caps still apply.
fn budgeted_sse_byte_stream(
    inner: impl futures::Stream<Item = reqwest::Result<bytes::Bytes>> + Send + 'static,
    max_bytes: usize,
    reservation: ResponseReservation,
) -> BoxStream<'static, Result<bytes::Bytes, CappedStreamError>> {
    let capped = per_event_capped_byte_stream(inner, max_bytes);
    futures::stream::try_unfold(
        (capped, 0u64, EventBoundaryState::default(), reservation),
        move |(mut stream, count, boundary, mut reservation)| {
            async move {
                let Some(chunk) = stream.next().await else {
                    return Ok(None);
                };
                let chunk = chunk?;
                // A chunk can hold several events. Charge the entire chunk plus
                // the previous unfinished event until the parser consumes it.
                let required_bytes = count.saturating_add(chunk.len() as u64);
                if required_bytes > AGGREGATE_RESPONSE_BUDGET_BYTES as u64 {
                    return Err(CappedStreamError::Budget(
                        CappedResponseBodyError::BudgetExhausted,
                    ));
                }
                reservation
                    .grow_to(required_bytes as usize)
                    .await
                    .map_err(CappedStreamError::Budget)?;
                let (count, boundary) =
                    account_event_bytes(&chunk, count, boundary, max_bytes as u64).map_err(
                        |event_bytes| CappedStreamError::TooLarge {
                            event_bytes,
                            max_bytes,
                        },
                    )?;
                Ok(Some((chunk, (stream, count, boundary, reservation))))
            }
        },
    )
    .boxed()
}

/// Account the bytes of `chunk` against the per-event counter, resetting
/// the counter at each `"\n\n"` delimiter (which may span this chunk and
/// the previous one).
///
/// On success, returns `(new_count, prev_chunk_ended_with_lf)`. On cap
/// breach, returns `Err(event_byte_count_that_exceeded)` — caller maps to
/// `CappedStreamError::TooLarge`.
///
/// Counts bytes after the final `\n\n` in this chunk toward the next event
/// (rather than discarding them as the naive "add full chunk, then reset"
/// would). Detects boundaries that span chunks (prev ends '\n', this
/// starts '\n').
#[derive(Clone, Copy, Debug, Default)]
struct EventBoundaryState {
    previous_line_ended: bool,
    pending_cr: bool,
}

fn account_event_bytes(
    chunk: &[u8],
    mut count: u64,
    mut state: EventBoundaryState,
    max_bytes: u64,
) -> Result<(u64, EventBoundaryState), u64> {
    for &byte in chunk {
        count = count.saturating_add(1);
        if count > max_bytes {
            return Err(count);
        }

        if state.pending_cr {
            state.pending_cr = false;
            if byte == b'\n' {
                if state.previous_line_ended {
                    count = 0;
                    state.previous_line_ended = false;
                } else {
                    state.previous_line_ended = true;
                }
                continue;
            }
            if state.previous_line_ended {
                count = 0;
                state.previous_line_ended = false;
            } else {
                state.previous_line_ended = true;
            }
        }

        match byte {
            b'\r' => state.pending_cr = true,
            b'\n' if state.previous_line_ended => {
                count = 0;
                state.previous_line_ended = false;
            }
            b'\n' => state.previous_line_ended = true,
            _ => state.previous_line_ended = false,
        }
    }
    Ok((count, state))
}

/// Legacy helper kept for the chunk_contains_event_boundary tests in
/// docs and review evidence. The new `account_event_bytes` function
/// supersedes it for the streaming path.
#[cfg(test)]
fn chunk_contains_event_boundary(chunk: &[u8], prev_ended_with_lf: bool) -> bool {
    if prev_ended_with_lf && chunk.first() == Some(&b'\n') {
        return true;
    }
    chunk.windows(2).any(|w| w == b"\n\n")
}

impl StreamableHttpClient for BodyCappedHttpClient {
    type Error = reqwest::Error;

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_token: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, StreamableHttpError<Self::Error>> {
        let mut request_builder = self
            .inner
            .get(uri.as_ref())
            .header(ACCEPT, [EVENT_STREAM_MIME_TYPE, JSON_MIME_TYPE].join(", "));
        if let Some(session_id) = session_id {
            request_builder = request_builder.header(HEADER_SESSION_ID, session_id.as_ref());
        }
        if let Some(last_event_id) = last_event_id {
            request_builder = request_builder.header(HEADER_LAST_EVENT_ID, last_event_id);
        }
        if let Some(auth_header) = auth_token {
            request_builder = request_builder.bearer_auth(auth_header);
        }
        request_builder = apply_custom_headers(request_builder, custom_headers)?;
        let response = request_builder.send().await.map_err(client_error)?;
        self.observe_scope_challenge(&response);
        if response.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED {
            return Err(StreamableHttpError::ServerDoesNotSupportSse);
        }
        let response = response.error_for_status().map_err(client_error)?;
        match response.headers().get(reqwest::header::CONTENT_TYPE) {
            Some(ct) => {
                if !ct.as_bytes().starts_with(EVENT_STREAM_MIME_TYPE.as_bytes())
                    && !ct.as_bytes().starts_with(JSON_MIME_TYPE.as_bytes())
                {
                    return Err(StreamableHttpError::UnexpectedContentType(Some(
                        String::from_utf8_lossy(ct.as_bytes()).to_string(),
                    )));
                }
            }
            None => {
                return Err(StreamableHttpError::UnexpectedContentType(None));
            }
        }
        let capped = budgeted_sse_byte_stream(
            response.bytes_stream(),
            self.max_bytes,
            self.budgets.reservation(ResponseClass::Subscription),
        );
        Ok(SseStream::from_bytes_stream(capped).boxed())
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session: Arc<str>,
        auth_token: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), StreamableHttpError<Self::Error>> {
        let mut request = self
            .inner
            .delete(uri.as_ref())
            .header(HEADER_SESSION_ID, session.as_ref());
        if let Some(auth_header) = auth_token {
            request = request.bearer_auth(auth_header);
        }
        request = apply_custom_headers(request, custom_headers)?;
        let response = request.send().await.map_err(client_error)?;
        self.observe_scope_challenge(&response);
        if response.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED {
            return Ok(());
        }
        response.error_for_status().map_err(client_error)?;
        Ok(())
    }

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_token: Option<String>,
        mut custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        let expected_response_id = jsonrpc_message_id(&message);
        let request_expects_response = matches!(&message, ClientJsonRpcMessage::Request(_));
        let method_header = jsonrpc_method_header(&message);
        let response_class = ResponseClass::for_method(method_header.as_ref());
        let is_discover_request = method_header
            .as_ref()
            .is_some_and(|method| method.as_bytes() == b"server/discover");
        let is_ordinary_request = request_expects_response
            && !method_header.as_ref().is_some_and(|method| {
                matches!(method.as_bytes(), b"server/discover" | b"initialize")
            });
        let mut request = self
            .inner
            .post(uri.as_ref())
            .header(ACCEPT, [EVENT_STREAM_MIME_TYPE, JSON_MIME_TYPE].join(", "));
        if let Some(auth_header) = auth_token {
            request = request.bearer_auth(auth_header);
        }
        // rmcp 3.x already adds Mcp-Method to the per-request custom-header
        // map for negotiated modern peers. Remove that copy before applying
        // headers because reqwest's `header` appends repeated values; the
        // strict SEP-2243 contract requires exactly one body-derived value.
        custom_headers.retain(|name, _| {
            !name.as_str().eq_ignore_ascii_case(HEADER_MCP_METHOD)
                && !name.as_str().eq_ignore_ascii_case(HEADER_MCP_NAME)
        });
        request = apply_custom_headers(request, custom_headers)?;
        if let Some(method) = method_header {
            request = request.header(HEADER_MCP_METHOD, method);
        }
        if let Some(name) = jsonrpc_name_header(&message) {
            request = request.header(HEADER_MCP_NAME, name);
        }
        let session_was_attached = session_id.is_some();
        if let Some(session_id) = session_id {
            request = request.header(HEADER_SESSION_ID, session_id.as_ref());
        }
        let response = request.json(&message).send().await.map_err(client_error)?;
        self.observe_scope_challenge(&response);
        if matches!(
            response.status(),
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        ) && let Some(header) = www_authenticate_header(response.headers()).map_err(|_| {
            StreamableHttpError::UnexpectedServerResponse(Cow::from(
                "invalid www-authenticate header value",
            ))
        })? {
            if response.status() == reqwest::StatusCode::UNAUTHORIZED {
                return Err(StreamableHttpError::AuthRequired(AuthRequiredError::new(
                    header,
                )));
            }
            let scope = required_scope_from_fields(response.headers());
            return Err(StreamableHttpError::InsufficientScope(
                InsufficientScopeError::new(header, scope),
            ));
        }
        let status = response.status();
        if matches!(
            status,
            reqwest::StatusCode::ACCEPTED | reqwest::StatusCode::NO_CONTENT
        ) {
            return Ok(StreamableHttpPostResponse::Accepted);
        }
        if status == reqwest::StatusCode::NOT_FOUND && session_was_attached {
            return Err(StreamableHttpError::SessionExpired);
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .map(|ct| String::from_utf8_lossy(ct.as_bytes()).to_string());
        let content_length = response.content_length();
        let response_session_id = response
            .headers()
            .get(HEADER_SESSION_ID)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        if status.is_success()
            && content_length == Some(0)
            && matches!(
                message,
                ClientJsonRpcMessage::Notification(_)
                    | ClientJsonRpcMessage::Response(_)
                    | ClientJsonRpcMessage::Error(_)
            )
        {
            return Ok(StreamableHttpPostResponse::Accepted);
        }
        // Non-success: read body with cap so a hostile error response can't OOM.
        if !status.is_success() {
            // A 429 is a rate limit for every method. Its status says it all:
            // read as the body's JSON-RPC error it would hold nothing, and a
            // body that stalls or finds the budget full would hide it.
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                return Err(StreamableHttpError::UnexpectedServerResponse(Cow::Owned(
                    format!("HTTP {status}{}", retry_after_suffix(response.headers())),
                )));
            }
            let (body_bytes, _reservation) = self.read_reserved(response, response_class).await?;
            let status_must_not_downgrade = is_discover_request
                && (matches!(
                    status,
                    reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
                ) || status.is_server_error());
            if !status_must_not_downgrade
                && content_type
                    .as_deref()
                    .is_some_and(|ct| ct.as_bytes().starts_with(JSON_MIME_TYPE.as_bytes()))
                && let Some(message) = parse_json_rpc_error(
                    &body_bytes,
                    expected_response_id.as_ref(),
                    is_discover_request,
                )
            {
                return Ok(StreamableHttpPostResponse::Json(
                    message,
                    response_session_id,
                ));
            }
            if let Some(message) = request_rejection_response(
                status,
                content_type.as_deref(),
                &body_bytes,
                expected_response_id.as_ref(),
                is_ordinary_request,
            ) {
                return Ok(StreamableHttpPostResponse::Json(
                    message,
                    response_session_id,
                ));
            }
            // The response body is upstream-controlled and may reflect bearer
            // credentials, signed URLs, personal data, or terminal controls.
            // It is parsed above only for a JSON-RPC error or a sanitized
            // structured rejection message; every other transport failure
            // exposes stable metadata, never raw body text.
            return Err(StreamableHttpError::UnexpectedServerResponse(Cow::Owned(
                sanitized_transport_error(status, &body_bytes),
            )));
        }
        match content_type.as_deref() {
            Some(ct) if ct.as_bytes().starts_with(EVENT_STREAM_MIME_TYPE.as_bytes()) => {
                let capped = budgeted_sse_byte_stream(
                    response.bytes_stream(),
                    self.max_bytes,
                    self.budgets.reservation(response_class),
                );
                Ok(StreamableHttpPostResponse::Sse(
                    SseStream::from_bytes_stream(capped).boxed(),
                    response_session_id,
                ))
            }
            Some(ct) if ct.as_bytes().starts_with(JSON_MIME_TYPE.as_bytes()) => {
                let (body_bytes, _reservation) =
                    self.read_reserved(response, response_class).await?;
                match serde_json::from_slice::<ServerJsonRpcMessage>(&body_bytes) {
                    Ok(message) => Ok(StreamableHttpPostResponse::Json(
                        message,
                        response_session_id,
                    )),
                    Err(e) => {
                        tracing::warn!(
                            request_expects_response,
                            "could not parse JSON response as ServerJsonRpcMessage: {e}"
                        );
                        if request_expects_response {
                            Err(StreamableHttpError::UnexpectedServerResponse(Cow::Owned(
                                sanitized_transport_error(status, &body_bytes),
                            )))
                        } else {
                            Ok(StreamableHttpPostResponse::Accepted)
                        }
                    }
                }
            }
            _ => {
                tracing::error!("unexpected content type: {:?}", content_type);
                Err(StreamableHttpError::UnexpectedContentType(content_type))
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;
    use serde_json::Value;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn build(max_bytes: usize) -> BodyCappedHttpClient {
        // See upstream/pool.rs::UpstreamPool::new for why this call is
        // needed under "rustls-no-provider" -- idempotent, safe to ignore Err.
        drop(rustls::crypto::ring::default_provider().install_default());
        let inner = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .redirect(same_origin_redirect_policy())
            .build()
            .expect("client");
        BodyCappedHttpClient::new(inner, max_bytes)
    }

    #[tokio::test]
    async fn redirects_preserve_same_origin_post_and_reject_other_origins() {
        for status in [307, 308] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/mcp"))
                .respond_with(ResponseTemplate::new(status).insert_header("location", "/target"))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/target"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(
                    r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#,
                    "application/json",
                ))
                .mount(&server)
                .await;
            let result = build(1024)
                .post_message(
                    format!("{}/mcp", server.uri()).into(),
                    jsonrpc_request(),
                    Some(Arc::from("session-1")),
                    Some("test-token".into()),
                    HashMap::from([(
                        HeaderName::from_static("x-api-key"),
                        HeaderValue::from_static("private-key"),
                    )]),
                )
                .await;
            assert!(result.is_ok(), "same-origin {status}: {result:?}");
            let requests = server.received_requests().await.expect("requests");
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[0].body, requests[1].body);
            assert_eq!(
                requests[1].headers.get("authorization").expect("auth"),
                "Bearer test-token"
            );
            assert_eq!(
                requests[1]
                    .headers
                    .get("x-api-key")
                    .expect("custom credential"),
                "private-key"
            );
            assert_eq!(
                requests[1].headers.get("mcp-session-id").expect("session"),
                "session-1"
            );
            assert_eq!(
                requests[0].headers.get("mcp-method"),
                requests[1].headers.get("mcp-method")
            );
        }
        let target = MockServer::start().await;
        let source = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{}/capture", target.uri())),
            )
            .mount(&source)
            .await;
        let _result = build(1024)
            .post_message(
                source.uri().into(),
                jsonrpc_request(),
                None,
                Some("test-token".into()),
                HashMap::from([(
                    HeaderName::from_static("x-api-key"),
                    HeaderValue::from_static("private-key"),
                )]),
            )
            .await;
        assert!(
            target
                .received_requests()
                .await
                .expect("requests")
                .is_empty(),
            "cross-origin redirect must not receive a request or custom credentials"
        );
    }

    #[tokio::test]
    async fn redirects_do_not_rewrite_posts_and_keep_response_limits() {
        for status in [301, 302, 303] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/mcp"))
                .respond_with(ResponseTemplate::new(status).insert_header("location", "/target"))
                .mount(&server)
                .await;
            let _result = build(1024)
                .post_message(
                    format!("{}/mcp", server.uri()).into(),
                    jsonrpc_request(),
                    None,
                    None,
                    HashMap::new(),
                )
                .await;
            assert_eq!(
                server.received_requests().await.expect("requests").len(),
                1,
                "must not follow method-rewriting {status}"
            );
        }
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(308).insert_header("location", "/target"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/target"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw("x".repeat(128), "application/json"),
            )
            .mount(&server)
            .await;
        let error = build(64)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request(),
                None,
                None,
                HashMap::new(),
            )
            .await
            .expect_err("response cap");
        assert!(error.to_string().contains("response_too_large"));
    }

    #[tokio::test]
    async fn redirects_reject_url_credentials_and_bound_loops() {
        let server = MockServer::start().await;
        let credential_target = server.uri().replacen("http://", "http://user:password@", 1);
        Mock::given(path("/credentials"))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{credential_target}/target")),
            )
            .mount(&server)
            .await;
        let _result = build(1024)
            .post_message(
                format!("{}/credentials", server.uri()).into(),
                jsonrpc_request(),
                None,
                None,
                HashMap::new(),
            )
            .await;
        assert_eq!(server.received_requests().await.expect("requests").len(), 1);
        Mock::given(path("/loop"))
            .respond_with(ResponseTemplate::new(308).insert_header("location", "/loop"))
            .mount(&server)
            .await;
        let error = build(1024)
            .post_message(
                format!("{}/loop", server.uri()).into(),
                jsonrpc_request(),
                None,
                None,
                HashMap::new(),
            )
            .await
            .expect_err("bounded loop");
        assert!(matches!(error, StreamableHttpError::Client(error) if error.is_redirect()));
        assert!(server.received_requests().await.expect("requests").len() <= 12);
    }

    #[tokio::test]
    async fn insufficient_scope_challenge_is_recorded_without_replaying_the_rpc() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(403).insert_header(
                "www-authenticate",
                r#"Bearer error="insufficient_scope", scope="files:write""#,
            ))
            .mount(&server)
            .await;
        let scopes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = Arc::clone(&scopes);
        let client = build(1024).with_scope_challenge_handler(Arc::new(move |scope| {
            observed.lock().unwrap().push(scope);
        }));
        let result = client
            .post_message(
                server.uri().into(),
                jsonrpc_request(),
                None,
                Some("subject-token".into()),
                HashMap::new(),
            )
            .await;
        assert!(matches!(
            result,
            Err(StreamableHttpError::InsufficientScope(_))
        ));
        assert_eq!(*scopes.lock().unwrap(), vec!["files:write".to_string()]);
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "a mutating RPC must not replay before explicit user authorization"
        );
    }

    #[tokio::test]
    async fn real_scope_challenge_drives_only_its_subjects_explicit_consent() {
        for challenges in [
            vec![r#"Bearer error="insufficient_scope", scope="files:write""#],
            vec![
                r#"Basic realm="gateway", Bearer error="insufficient_scope", scope="files:write""#,
            ],
            vec![
                r#"Bearer error="insufficient_scope", scope="files:write", Basic realm="gateway""#,
            ],
            vec![
                r#"Basic realm="gateway""#,
                r#"Bearer error="insufficient_scope", scope="files:write""#,
            ],
        ] {
            real_scope_challenge_consent(challenges).await;
        }
    }

    async fn real_scope_challenge_consent(challenges: Vec<&'static str>) {
        use labby_auth::upstream::{cache::OauthClientCache, manager::UpstreamOauthManager};
        let server = MockServer::start().await;
        let mut response = ResponseTemplate::new(403);
        for challenge in challenges {
            response = response.append_header("www-authenticate", challenge);
        }
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(response)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(401).insert_header(
                "www-authenticate",
                format!(r#"Bearer resource_metadata="{}/metadata""#, server.uri()),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/metadata"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "resource":format!("{}/mcp",server.uri()), "authorization_servers":[server.uri()]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer":server.uri(), "authorization_endpoint":format!("{}/authorize",server.uri()),
                "token_endpoint":format!("{}/token",server.uri()), "code_challenge_methods_supported":["S256"],
                "scopes_supported":["read","files:write","admin"]
            }))).mount(&server).await;
        let db = labby_auth::sqlite::SqliteStore::open_with_key(
            tempfile::tempdir().unwrap().keep().join("auth.db"),
            Some(
                labby_auth::at_rest::TokenEncryptionKey::from_encoded(
                    "0000000000000000000000000000000000000000000000000000000000000000",
                )
                .unwrap(),
            ),
        )
        .await
        .unwrap();
        let config: labby_runtime::gateway_config::UpstreamConfig = serde_json::from_value(serde_json::json!({
            "name":"scoped", "url":format!("{}/mcp",server.uri()),
            "oauth":{"mode":"authorization_code_pkce","registration":{"strategy":"preregistered","client_id":"client"},"scopes":["read"]}
        })).unwrap();
        let manager = UpstreamOauthManager::new(
            db,
            labby_auth::upstream::encryption::load_key(
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            )
            .unwrap(),
            config.clone(),
            "http://127.0.0.1/callback".into(),
        );
        let managers = Arc::new(dashmap::DashMap::new());
        managers.insert("scoped".into(), manager.clone());
        let cache = OauthClientCache::new(managers);
        let client = build(1024)
            .with_scope_challenge_handler(cache.scope_challenge_handler(&config, "alice").unwrap());
        let result = client
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request(),
                None,
                Some("alice-token".into()),
                HashMap::new(),
            )
            .await;
        assert!(matches!(
            result,
            Err(StreamableHttpError::InsufficientScope(_))
        ));
        assert_eq!(manager.required_scope_upgrade("alice"), vec!["files:write"]);
        assert_eq!(manager.required_scope_upgrade("bob"), Vec::<String>::new());
        let consent = manager.begin_authorization("alice").await.unwrap();
        let url = url::Url::parse(&consent.authorization_url).unwrap();
        let query = url.query_pairs().collect::<HashMap<_, _>>();
        assert_eq!(query.get("scope").unwrap(), "files:write read");
        assert_eq!(query.get("code_challenge_method").unwrap(), "S256");
        assert!(query.contains_key("state"));
        assert_eq!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|request| request.method.as_str() == "POST")
                .count(),
            1,
            "consent preparation must not replay the original RPC"
        );
        // A replacement credential fences both future observations and the
        // previously recorded challenge before another consent is generated.
        {
            let _writer = cache.invalidation_barrier().write_owned().await;
            cache.advance_subject_epoch("scoped", "alice");
        }
        assert_eq!(
            manager.required_scope_upgrade("alice"),
            Vec::<String>::new()
        );
        let _result = client
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request(),
                None,
                None,
                HashMap::new(),
            )
            .await;
        assert_eq!(
            manager.required_scope_upgrade("alice"),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn unrelated_forbidden_challenge_cannot_request_scope_escalation() {
        for challenge in [
            r#"Bearer error="access_denied", scope="admin""#,
            r#"Basic scope="admin""#,
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(403).insert_header("www-authenticate", challenge),
                )
                .mount(&server)
                .await;
            let scopes = Arc::new(std::sync::Mutex::new(Vec::new()));
            let observed = Arc::clone(&scopes);
            let client = build(1024).with_scope_challenge_handler(Arc::new(move |scope| {
                observed.lock().unwrap().push(scope);
            }));
            let _result = client
                .post_message(
                    server.uri().into(),
                    jsonrpc_request(),
                    None,
                    None,
                    HashMap::new(),
                )
                .await;
            assert!(scopes.lock().unwrap().is_empty());
        }
    }

    fn call_reservation(budget: &Arc<tokio::sync::Semaphore>) -> ResponseReservation {
        ResponseBudgets::fixed_for_tests(Arc::clone(budget)).reservation(ResponseClass::Call)
    }

    #[test]
    fn caller_limit_cannot_exceed_the_aggregate_budget() {
        let client = build(AGGREGATE_RESPONSE_BUDGET_BYTES + 1);
        assert_eq!(client.max_bytes(), AGGREGATE_RESPONSE_BUDGET_BYTES);
        assert_eq!(build(1024).max_bytes(), 1024);
    }

    #[tokio::test]
    async fn idle_sse_connections_do_not_starve_unrelated_responses() {
        drop(rustls::crypto::ring::default_provider().install_default());
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw("data: hello\n\n", "text/event-stream"),
            )
            .mount(&server)
            .await;
        // Enough capacity for two maximum-sized responses, but many tiny streams.
        let budget = Arc::new(tokio::sync::Semaphore::new(20 * 1024));
        let client = BodyCappedHttpClient::with_response_budget(
            reqwest::Client::new(),
            10 * 1024 * 1024,
            Arc::clone(&budget),
        );
        let mut streams = Vec::new();
        for _ in 0..12 {
            streams.push(
                client
                    .get_stream(server.uri().into(), None, None, None, HashMap::new())
                    .await
                    .expect("idle SSE must not reserve the maximum response size"),
            );
        }
        for stream in &mut streams {
            let event = stream.next().await.unwrap().unwrap();
            assert_eq!(event.data.as_deref(), Some("hello"));
        }
        // Retain all streams: a normal response must still have memory admission.
        client
            .budgets
            .reservation(ResponseClass::Call)
            .grow_to(client.max_bytes)
            .await
            .expect("tiny SSE streams must leave room for ordinary responses");
        drop(streams);
        assert_eq!(budget.available_permits(), 20 * 1024);
    }

    /// Answers that arrive slowly occupy only what they have delivered, so
    /// neither calls to another server nor its catalog listing wait for them.
    #[tokio::test]
    async fn slow_answers_from_one_server_leave_other_servers_usable() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow_url: Arc<str> = format!("http://{}/mcp", listener.local_addr().unwrap()).into();
        let (answering, mut answers) = tokio::sync::mpsc::unbounded_channel();
        let slow_server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                assert!(stream.read(&mut [0_u8; 4096]).await.unwrap() > 0);
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 3000000\r\n\r\n{")
                    .await
                    .unwrap();
                tokio::spawn(async move {
                    let _open = stream;
                    std::future::pending::<()>().await;
                });
                answering.send(()).unwrap();
            }
        });
        let healthy = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#,
                "application/json",
            ))
            .mount(&healthy)
            .await;
        let max_bytes = 24 * 1024 * 1024;
        let slow_client = build(max_bytes);
        let mut slow_calls = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let client = slow_client.clone();
            let url = Arc::clone(&slow_url);
            slow_calls.spawn(async move {
                let call = jsonrpc_request_with_method("tools/call");
                drop(
                    client
                        .post_message(url, call, None, None, HashMap::new())
                        .await,
                );
            });
            answers.recv().await.unwrap();
        }

        for rpc in ["tools/call", "tools/list"] {
            build(max_bytes)
                .post_message(
                    format!("{}/mcp", healthy.uri()).into(),
                    jsonrpc_request_with_method(rpc),
                    None,
                    None,
                    HashMap::new(),
                )
                .await
                .unwrap_or_else(|error| panic!("{rpc} on the other server: {error}"));
        }
        slow_calls.shutdown().await;
        slow_server.abort();
    }

    /// A full round of parallel calls whose answers together exceed the
    /// upstream's share: they finish one after another instead of all waiting
    /// for bytes that the others hold.
    #[tokio::test(flavor = "multi_thread")]
    async fn large_answers_arriving_together_all_complete() {
        let answer = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {"content": [{"type": "text", "text": "x".repeat(10_000_000)}]},
        })
        .to_string();
        for content_type in [JSON_MIME_TYPE, EVENT_STREAM_MIME_TYPE] {
            let body = if content_type == JSON_MIME_TYPE {
                answer.clone()
            } else {
                format!("data: {answer}\n\n")
            };
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(body, content_type))
                .mount(&server)
                .await;
            let client = BodyCappedHttpClient::new(reqwest::Client::new(), 24 * 1024 * 1024)
                .for_upstream(content_type);
            let mut calls = tokio::task::JoinSet::new();
            for _ in 0..8 {
                let client = client.clone();
                let url = Arc::from(server.uri());
                calls.spawn(async move {
                    let call = jsonrpc_request_with_method("tools/call");
                    match client
                        .post_message(url, call, None, None, HashMap::new())
                        .await
                        .map_err(|error| error.to_string())?
                    {
                        StreamableHttpPostResponse::Json(..) => Ok(()),
                        StreamableHttpPostResponse::Sse(mut events, _) => {
                            let event = events.next().await.ok_or("no event")?;
                            event.map(drop).map_err(|error| error.to_string())
                        }
                        _ => Err("no answer".to_string()),
                    }
                });
            }
            let outcomes = calls.join_all().await;
            assert_eq!(outcomes, vec![Ok(()); 8], "{content_type}");
        }
    }

    #[tokio::test]
    async fn sse_partial_event_growth_stays_inside_aggregate_budget() {
        let budget = Arc::new(tokio::sync::Semaphore::new(1));
        let chunks = futures::stream::iter([
            Ok(bytes::Bytes::from(vec![b'a'; 700])),
            Ok(bytes::Bytes::from(vec![b'b'; 700])),
        ]);
        let mut stream = budgeted_sse_byte_stream(chunks, 4096, call_reservation(&budget));
        assert_eq!(stream.next().await.unwrap().unwrap().len(), 700);
        assert_eq!(budget.available_permits(), 0);
        assert!(matches!(
            stream.next().await.unwrap(),
            Err(CappedStreamError::Budget(
                CappedResponseBodyError::BudgetExhausted
            ))
        ));
        assert!(
            stream.next().await.is_none(),
            "budget failure terminates the stream"
        );
        assert_eq!(budget.available_permits(), 1);
    }

    #[tokio::test]
    async fn sse_completed_events_do_not_accumulate_reservations() {
        let budget = Arc::new(tokio::sync::Semaphore::new(1));
        let chunks = futures::stream::iter(
            (0..100).map(|_| Ok(bytes::Bytes::from(format!("data: {}\n\n", "x".repeat(700))))),
        );
        let mut stream = SseStream::from_bytes_stream(budgeted_sse_byte_stream(
            chunks,
            1024,
            call_reservation(&budget),
        ));
        let mut count = 0;
        while let Some(event) = stream.next().await {
            assert_eq!(event.unwrap().data.unwrap().len(), 700);
            count += 1;
        }
        assert_eq!(count, 100);
        assert_eq!(budget.available_permits(), 1);
    }

    #[tokio::test]
    async fn retained_stream_budget_fails_with_bounded_admission_and_recovers() {
        let budget = Arc::new(tokio::sync::Semaphore::new(1));
        let retained = Arc::clone(&budget).acquire_owned().await.unwrap();
        let result = tokio::time::timeout(
            response_budget::RESPONSE_BUDGET_WAIT * 3,
            call_reservation(&budget).grow_to(1),
        )
        .await
        .expect("admission must not wait for a long-lived SSE stream to close");
        assert!(matches!(
            result,
            Err(CappedResponseBodyError::BudgetExhausted)
        ));
        drop(retained);
        call_reservation(&budget).grow_to(1).await.unwrap();
        budget.close();
        assert!(matches!(
            call_reservation(&budget).grow_to(1).await,
            Err(CappedResponseBodyError::BudgetClosed)
        ));
    }

    #[tokio::test]
    async fn aggregate_budget_bounds_near_cap_responses_at_fleet_scale() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        drop(rustls::crypto::ring::default_provider().install_default());
        for request_count in [10_usize, 100, 1000] {
            let per_response = 10 * 1024 * 1024;
            let permits_per_response = per_response / response_budget::RESPONSE_BUDGET_QUANTUM;
            let budget = Arc::new(tokio::sync::Semaphore::new(permits_per_response * 8));
            let client = BodyCappedHttpClient::with_response_budget(
                reqwest::Client::new(),
                per_response,
                budget,
            );
            let active = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let mut tasks = tokio::task::JoinSet::new();
            for _ in 0..request_count {
                let client = client.clone();
                let active = Arc::clone(&active);
                let peak = Arc::clone(&peak);
                tasks.spawn(async move {
                    let mut reservation = client.budgets.reservation(ResponseClass::Call);
                    reservation.grow_to(per_response).await.unwrap();
                    let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
            while tasks.join_next().await.is_some() {}
            assert!(peak.load(Ordering::SeqCst) <= 8, "scale={request_count}");
            assert_eq!(active.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn shared_capped_reader_rejects_before_materializing_oversized_body() {
        drop(rustls::crypto::ring::default_provider().install_default());
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/oversized"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 4096]))
            .mount(&server)
            .await;
        let response = reqwest::Client::new()
            .get(format!("{}/oversized", server.uri()))
            .send()
            .await
            .unwrap();
        let error = read_response_body_capped(response, 1024).await.unwrap_err();
        assert!(matches!(error, CappedResponseBodyError::TooLarge { .. }));
    }

    fn jsonrpc_request() -> ClientJsonRpcMessage {
        jsonrpc_request_with_method("tools/list")
    }

    fn jsonrpc_request_with_method(method: &str) -> ClientJsonRpcMessage {
        serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": {}
        }))
        .expect("valid jsonrpc")
    }

    fn jsonrpc_notification() -> ClientJsonRpcMessage {
        serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        }))
        .expect("valid notification")
    }

    #[tokio::test]
    async fn skills_json_response_retains_extension_fields() {
        let server = MockServer::start().await;
        let payload = serde_json::json!({
            "jsonrpc": "2.0", "id": 1,
            "result": {
                "skills": [{"uri": "skill://fixture/example/SKILL.md", "name": "example"}],
                "nextCursor": "page-2", "ttlMs": 5000, "cacheScope": "private"
            }
        });
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(200).set_body_json(payload.clone()))
            .mount(&server)
            .await;
        let response = build(4096)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request_with_method("skills/list"),
                None,
                None,
                HashMap::new(),
            )
            .await
            .expect("skills response");
        let StreamableHttpPostResponse::Json(message, _) = response else {
            panic!("Skills responses must retain raw extension fields: {response:?}");
        };
        assert_eq!(serde_json::to_value(message).unwrap(), payload);
    }

    #[test]
    fn www_authenticate_header_joins_repeated_fields_in_order() {
        let mut headers = reqwest::header::HeaderMap::new();
        assert_eq!(www_authenticate_header(&headers).unwrap(), None);
        headers.append(
            WWW_AUTHENTICATE,
            HeaderValue::from_static(r#"Basic realm="proxy""#),
        );
        headers.append(
            WWW_AUTHENTICATE,
            HeaderValue::from_static(r#"Bearer error="insufficient_scope", scope="mcp:write""#),
        );
        assert_eq!(
            www_authenticate_header(&headers).unwrap().as_deref(),
            Some(r#"Basic realm="proxy", Bearer error="insufficient_scope", scope="mcp:write""#)
        );
        assert_eq!(
            required_scope_from_fields(&headers).as_deref(),
            Some("mcp:write")
        );
    }

    #[test]
    fn www_authenticate_header_rejects_a_malformed_later_field() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.append(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        headers.append(
            WWW_AUTHENTICATE,
            HeaderValue::from_bytes(b"Basic realm=\"\xff\"").unwrap(),
        );
        assert!(www_authenticate_header(&headers).is_err());
    }

    #[tokio::test]
    async fn post_message_keeps_bearer_challenge_behind_a_proxy_challenge() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(401)
                    .append_header("www-authenticate", r#"Basic realm="proxy""#)
                    .append_header(
                        "www-authenticate",
                        r#"Bearer resource_metadata="https://lab.example/prm", scope="mcp:read""#,
                    ),
            )
            .mount(&server)
            .await;
        let error = build(1024 * 1024)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request(),
                None,
                None,
                HashMap::new(),
            )
            .await
            .unwrap_err();
        let StreamableHttpError::AuthRequired(error) = error else {
            panic!("expected AuthRequired, got {error:?}");
        };
        assert!(error.www_authenticate_header.contains("resource_metadata="));
        assert!(error.www_authenticate_header.starts_with("Basic realm="));
    }

    #[test]
    fn bearer_scope_parser_rejects_parameter_name_substrings() {
        assert_eq!(
            extract_scope_from_header(
                r#"Bearer error="insufficient_scope", fooscope="admin", scope="mcp:write""#,
            ),
            Some("mcp:write".to_string())
        );
        assert_eq!(
            extract_scope_from_header(r#"Bearer error="insufficient_scope", fooscope="admin""#),
            None
        );
    }

    #[tokio::test]
    async fn post_message_injects_mcp_method_from_jsonrpc_body() {
        let server = MockServer::start().await;
        let strict_contract_matched = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let strict_contract_matched_for_response = Arc::clone(&strict_contract_matched);
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(move |request: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("valid JSON-RPC");
                let expected = body
                    .get("method")
                    .and_then(Value::as_str)
                    .expect("JSON-RPC method");
                let actual = request
                    .headers
                    .get(HEADER_MCP_METHOD)
                    .and_then(|value| value.to_str().ok());
                let value_count = request.headers.get_all(HEADER_MCP_METHOD).iter().count();

                if actual != Some(expected) || value_count != 1 {
                    return ResponseTemplate::new(400).set_body_json(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "error": {
                            "code": rmcp::model::ErrorCode::HEADER_MISMATCH.0,
                            "message": "the request headers and body disagree"
                        }
                    }));
                }
                strict_contract_matched_for_response
                    .store(true, std::sync::atomic::Ordering::SeqCst);

                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "error": {"code": -32601, "message": "test response"}
                }))
            })
            .mount(&server)
            .await;

        let client = build(1024 * 1024);
        let uri: Arc<str> = format!("{}/mcp", server.uri()).into();
        let mut custom_headers = HashMap::new();
        custom_headers.insert(
            HeaderName::from_static("mcp-method"),
            HeaderValue::from_static("incorrect-method"),
        );
        let result = client
            .post_message(
                uri,
                jsonrpc_request_with_method("server/discover"),
                None,
                None,
                custom_headers,
            )
            .await;

        assert!(
            result.is_ok(),
            "strict MCP endpoint should accept request: {result:?}"
        );
        assert!(
            strict_contract_matched.load(std::sync::atomic::Ordering::SeqCst),
            "request must carry exactly one body-derived Mcp-Method header"
        );
    }

    #[tokio::test]
    async fn post_message_injects_exactly_one_mcp_name_from_jsonrpc_body() {
        let server = MockServer::start().await;
        let strict_contract_matched = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let strict_contract_matched_for_response = Arc::clone(&strict_contract_matched);
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(move |request: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("valid JSON-RPC");
                let expected = body
                    .pointer("/params/name")
                    .and_then(Value::as_str)
                    .expect("tools/call params.name");
                let actual = request
                    .headers
                    .get(HEADER_MCP_NAME)
                    .and_then(|value| value.to_str().ok());
                let value_count = request.headers.get_all(HEADER_MCP_NAME).iter().count();

                if actual != Some(expected) || value_count != 1 {
                    return ResponseTemplate::new(400).set_body_json(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "error": {
                            "code": rmcp::model::ErrorCode::HEADER_MISMATCH.0,
                            "message": "the request headers and body disagree"
                        }
                    }));
                }
                strict_contract_matched_for_response
                    .store(true, std::sync::atomic::Ordering::SeqCst);

                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "error": {"code": -32601, "message": "test response"}
                }))
            })
            .mount(&server)
            .await;

        let message: ClientJsonRpcMessage = serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "get_issue",
                "arguments": {"id": "U8-477"}
            }
        }))
        .expect("valid tools/call request");
        let mut custom_headers = HashMap::new();
        custom_headers.insert(
            HeaderName::from_static("mcp-name"),
            HeaderValue::from_static("incorrect-name"),
        );
        let result = build(1024 * 1024)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                message,
                None,
                None,
                custom_headers,
            )
            .await;

        assert!(
            result.is_ok(),
            "strict MCP endpoint should accept request: {result:?}"
        );
        assert!(
            strict_contract_matched.load(std::sync::atomic::Ordering::SeqCst),
            "request must carry exactly one body-derived Mcp-Name header"
        );
    }

    /// SEP-3415 names every Events request but `events/list` by `params.name`;
    /// a strict upstream rejects one without `Mcp-Name` with `-32020`.
    #[test]
    fn events_requests_carry_their_event_name() {
        let header = |method: &str| {
            let message: ClientJsonRpcMessage = serde_json::from_value(serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": method,
                "params": {"name": "conformance.counter"}
            }))
            .expect("valid events request");
            jsonrpc_name_header(&message)
        };
        for method in [
            "events/poll",
            "events/stream",
            "events/subscribe",
            "events/unsubscribe",
        ] {
            assert_eq!(
                header(method)
                    .as_ref()
                    .and_then(|value| value.to_str().ok()),
                Some("conformance.counter"),
                "{method} must carry Mcp-Name"
            );
        }
        assert!(
            header("events/list").is_none(),
            "events/list is not a named request"
        );
    }

    #[tokio::test]
    async fn post_message_preserves_mcp_param_headers() {
        let server = MockServer::start().await;
        let param_header_matched = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let param_header_matched_for_response = Arc::clone(&param_header_matched);
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(move |request: &wiremock::Request| {
                let actual = request
                    .headers
                    .get("mcp-param-owner")
                    .and_then(|value| value.to_str().ok());
                if actual == Some("dinglebear-ai") {
                    param_header_matched_for_response
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "error": {"code": -32601, "message": "test response"}
                }))
            })
            .mount(&server)
            .await;

        let message: ClientJsonRpcMessage = serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "pull_request_read",
                "arguments": {"owner": "dinglebear-ai", "repo": "labby"}
            }
        }))
        .expect("valid tools/call request");
        let mut custom_headers = HashMap::new();
        custom_headers.insert(
            HeaderName::from_static("mcp-param-owner"),
            HeaderValue::from_static("dinglebear-ai"),
        );

        build(1024 * 1024)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                message,
                None,
                None,
                custom_headers,
            )
            .await
            .expect("request with rmcp parameter mirror succeeds");

        assert!(
            param_header_matched.load(std::sync::atomic::Ordering::SeqCst),
            "BodyCappedHttpClient must not strip rmcp's Mcp-Param-* headers"
        );
    }

    #[tokio::test]
    async fn allows_response_under_cap() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#.as_bytes().to_vec(),
                "application/json",
            ))
            .mount(&server)
            .await;

        let client = build(10 * 1024 * 1024);
        let uri: Arc<str> = format!("{}/mcp", server.uri()).into();
        let result = client
            .post_message(uri, jsonrpc_request(), None, None, HashMap::new())
            .await;
        assert!(result.is_ok(), "small response should succeed: {result:?}");
    }

    #[tokio::test]
    async fn malformed_json_request_response_is_terminal_and_redacted() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(b"{not-json Bearer top-secret".to_vec(), "application/json"),
            )
            .mount(&server)
            .await;

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            build(1024).post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request(),
                None,
                None,
                HashMap::new(),
            ),
        )
        .await
        .expect("malformed request response must terminate promptly");
        let error = result.expect_err("malformed JSON for a request must be terminal");
        let text = error.to_string();
        assert!(
            matches!(error, StreamableHttpError::UnexpectedServerResponse(_)),
            "unexpected error: {text}"
        );
        assert!(
            !text.contains("top-secret"),
            "raw upstream body leaked: {text}"
        );
    }

    #[tokio::test]
    async fn malformed_json_notification_response_remains_accepted() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(b"{not-json".to_vec(), "application/json"),
            )
            .mount(&server)
            .await;

        let response = build(1024)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_notification(),
                None,
                None,
                HashMap::new(),
            )
            .await
            .expect("malformed notification response remains accepted");

        assert!(matches!(response, StreamableHttpPostResponse::Accepted));
    }

    #[tokio::test]
    async fn discover_client_error_is_recorrelated_without_losing_error_code() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "jsonrpc": "2.0",
                "id": "server-error",
                "error": {
                    "code": rmcp::model::ErrorCode::UNSUPPORTED_PROTOCOL_VERSION.0,
                    "message": "unsupported protocol version"
                }
            })))
            .mount(&server)
            .await;

        let response = build(1024)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request_with_method("server/discover"),
                None,
                None,
                HashMap::new(),
            )
            .await
            .expect("sessionless discover rejection must remain a JSON-RPC response");

        let StreamableHttpPostResponse::Json(message, _) = response else {
            panic!("discover rejection must be re-correlated as JSON-RPC: {response:?}");
        };
        let value = serde_json::to_value(message).expect("serialize response");
        assert_eq!(value.get("id"), Some(&serde_json::json!(1)));
        assert_eq!(
            value.pointer("/error/code").and_then(Value::as_i64),
            Some(i64::from(
                rmcp::model::ErrorCode::UNSUPPORTED_PROTOCOL_VERSION.0
            ))
        );
    }

    #[tokio::test]
    async fn discover_operational_http_errors_preserve_status_for_fail_closed_classification() {
        for status in [429, 500, 503] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/mcp"))
                .respond_with(
                    ResponseTemplate::new(status).set_body_json(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "error": {
                            "code": rmcp::model::ErrorCode::METHOD_NOT_FOUND.0,
                            "message": "method not found"
                        }
                    })),
                )
                .mount(&server)
                .await;

            let error = build(1024)
                .post_message(
                    format!("{}/mcp", server.uri()).into(),
                    jsonrpc_request_with_method("server/discover"),
                    None,
                    None,
                    HashMap::new(),
                )
                .await
                .expect_err("operational discover failures must retain HTTP status");

            let text = error.to_string();
            assert!(
                matches!(error, StreamableHttpError::UnexpectedServerResponse(_)),
                "HTTP {status}: {text}"
            );
            assert!(text.contains(&format!("HTTP {status}")), "got: {text}");
        }
    }

    #[tokio::test]
    async fn rate_limit_keeps_the_upstreams_retry_after_seconds() {
        for (retry_after, expected) in [
            (Some("42"), "HTTP 429 Too Many Requests; retry after 42 s"),
            (
                Some("Wed, 21 Oct 2026 07:28:00 GMT"),
                "HTTP 429 Too Many Requests",
            ),
            (None, "HTTP 429 Too Many Requests"),
        ] {
            let server = MockServer::start().await;
            let mut response = ResponseTemplate::new(429).set_body_string("slow down");
            if let Some(value) = retry_after {
                response = response.insert_header("retry-after", value);
            }
            Mock::given(method("POST"))
                .and(path("/mcp"))
                .respond_with(response)
                .mount(&server)
                .await;

            let error = build(1024)
                .post_message(
                    format!("{}/mcp", server.uri()).into(),
                    jsonrpc_request_with_method("tools/call"),
                    None,
                    None,
                    HashMap::new(),
                )
                .await
                .expect_err("a 429 is an error");

            assert_eq!(
                error.to_string(),
                format!("unexpected server response: {expected}")
            );
        }
    }

    #[tokio::test]
    async fn rate_limit_is_kept_when_its_body_is_over_the_cap() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("retry-after", "42")
                    .set_body_string("x".repeat(100)),
            )
            .mount(&server)
            .await;
        let error = build(16)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request_with_method("tools/call"),
                None,
                None,
                HashMap::new(),
            )
            .await
            .expect_err("429")
            .to_string();
        assert!(
            error.contains("HTTP 429") && error.contains("42"),
            "{error}"
        );
    }

    /// The status is the answer, so a 429 waits for neither the rest of its
    /// body nor a share of the response budget.
    #[tokio::test]
    async fn rate_limit_is_kept_when_its_body_stalls_and_the_budget_is_full() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        drop(rustls::crypto::ring::default_provider().install_default());
        for permits in [AGGREGATE_RESPONSE_BUDGET_BYTES / 1024, 0] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                assert!(stream.read(&mut [0_u8; 4096]).await.unwrap() > 0);
                stream
                    .write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 42\r\nContent-Length: 100\r\n\r\n")
                    .await
                    .unwrap();
                std::future::pending::<()>().await;
            });
            let client = BodyCappedHttpClient::with_response_budget(
                reqwest::Client::new(),
                1024,
                Arc::new(tokio::sync::Semaphore::new(permits)),
            );
            let error = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                client.post_message(
                    format!("http://{address}/mcp").into(),
                    jsonrpc_request_with_method("tools/call"),
                    None,
                    None,
                    HashMap::new(),
                ),
            )
            .await
            .expect("answers without the body")
            .expect_err("a 429 is an error");
            assert_eq!(
                error.to_string(),
                "unexpected server response: HTTP 429 Too Many Requests; retry after 42 s",
                "{permits} permits"
            );
            server.abort();
        }
    }

    #[tokio::test]
    async fn transport_errors_do_not_name_the_upstream_url() {
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = closed.local_addr().unwrap();
        drop(closed);
        let failing = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(500))
            .mount(&failing)
            .await;
        let client = build(1024);
        for base in [format!("http://{address}"), failing.uri()] {
            let url: Arc<str> = format!("{base}/mcp?api_key=made-up").into();
            let post = client
                .post_message(
                    url.clone(),
                    jsonrpc_request_with_method("tools/call"),
                    None,
                    None,
                    HashMap::new(),
                )
                .await
                .expect_err("post fails");
            let get = client
                .get_stream(url.clone(), None, None, None, HashMap::new())
                .await
                .err()
                .expect("get fails");
            let delete = client
                .delete_session(url, "s".into(), None, HashMap::new())
                .await
                .expect_err("delete fails");
            for error in [post, get, delete] {
                let text = format!("{error} {error:?}");
                assert!(
                    !text.contains("made-up") && !text.contains("/mcp"),
                    "{text}"
                );
            }
        }
    }

    #[tokio::test]
    async fn rate_limit_is_kept_for_every_method_whatever_its_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("retry-after", "42")
                    .set_body_json(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "error": {"code": -32000, "message": "Too many requests"}
                    })),
            )
            .mount(&server)
            .await;
        for name in ["server/discover", "initialize", "tools/list", "tools/call"] {
            let error = build(1024)
                .post_message(
                    format!("{}/mcp", server.uri()).into(),
                    jsonrpc_request_with_method(name),
                    None,
                    None,
                    HashMap::new(),
                )
                .await
                .expect_err("a 429 is an error");
            assert_eq!(
                error.to_string(),
                "unexpected server response: HTTP 429 Too Many Requests; retry after 42 s",
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn non_success_jsonrpc_error_with_matching_id_is_delivered() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(500).set_body_json(serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "error": {"code": -32603, "message": "upstream failed"}
            })))
            .mount(&server)
            .await;

        let result = build(1024)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request(),
                None,
                None,
                HashMap::new(),
            )
            .await;

        assert!(
            matches!(result, Ok(StreamableHttpPostResponse::Json(_, _))),
            "matching JSON-RPC error must resolve the pending request: {result:?}"
        );
    }

    #[tokio::test]
    async fn non_success_jsonrpc_error_with_mismatched_id_is_terminal_transport_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(500).set_body_json(serde_json::json!({
                "jsonrpc": "2.0",
                "id": 99,
                "error": {"code": -32603, "message": "wrong request"}
            })))
            .mount(&server)
            .await;

        let error = build(1024)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request(),
                None,
                None,
                HashMap::new(),
            )
            .await
            .expect_err("mismatched JSON-RPC errors must fail the send immediately");

        assert!(error.to_string().contains("HTTP 500"), "got: {error}");
    }

    #[tokio::test]
    async fn non_success_jsonrpc_error_with_null_id_is_terminal_transport_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(500).set_body_json(serde_json::json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": {
                    "code": -32603,
                    "message": "Internal error",
                    "data": {"reason": "response_too_large", "limit": 64_000_000}
                }
            })))
            .mount(&server)
            .await;

        let error = build(1024)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request(),
                None,
                None,
                HashMap::new(),
            )
            .await
            .expect_err("uncorrelated JSON-RPC errors must fail the send immediately");

        assert!(error.to_string().contains("HTTP 500"), "got: {error}");
    }

    #[tokio::test]
    async fn non_json_error_body_is_never_exposed() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(
                ResponseTemplate::new(500)
                    .set_body_raw(b"Bearer top-secret\n\x1b[31mforged".to_vec(), "text/plain"),
            )
            .mount(&server)
            .await;

        let error = build(1024)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                jsonrpc_request(),
                None,
                None,
                HashMap::new(),
            )
            .await
            .expect_err("upstream failure must remain an error");
        let text = error.to_string();
        assert!(text.contains("500"));
        assert!(!text.contains("top-secret"));
        assert!(!text.contains("forged"));
        assert!(!text.contains('\u{1b}'));
    }

    #[test]
    fn compatibility_marker_scan_is_bounded_to_a_small_prefix() {
        let status = reqwest::StatusCode::BAD_REQUEST;
        let mut body = vec![b'x'; COMPATIBILITY_MARKER_SCAN_BYTES];
        body.extend_from_slice(b" method not found");
        assert_eq!(
            sanitized_transport_error(status, &body),
            "HTTP 400 Bad Request"
        );

        let mut body = b"method not found".to_vec();
        body.resize(COMPATIBILITY_MARKER_SCAN_BYTES * 4, b'x');
        assert_eq!(
            sanitized_transport_error(status, &body),
            "HTTP 400 Bad Request: method not found"
        );
    }

    #[tokio::test]
    async fn rejects_oversized_response_body() {
        let server = MockServer::start().await;
        let big = "x".repeat(5 * 1024 * 1024);
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                format!(r#"{{"jsonrpc":"2.0","id":1,"result":"{big}"}}"#).into_bytes(),
                "application/json",
            ))
            .mount(&server)
            .await;

        let client = build(1024 * 1024); // 1 MB cap
        let uri: Arc<str> = format!("{}/mcp", server.uri()).into();
        let result = client
            .post_message(uri, jsonrpc_request(), None, None, HashMap::new())
            .await;
        let err = result.expect_err("must reject oversized body");
        let s = format!("{err:?}");
        assert!(
            s.contains("response_too_large"),
            "expected response_too_large, got: {s}"
        );
    }

    #[test]
    fn capped_stream_error_display_contains_token() {
        let e = CappedStreamError::TooLarge {
            event_bytes: 12345,
            max_bytes: 1024,
        };
        let msg = format!("{e}");
        assert!(msg.contains("response_too_large"), "got: {msg}");
        assert!(msg.contains("12345"));
        assert!(msg.contains("1024"));
    }

    #[test]
    fn chunk_contains_event_boundary_intra_chunk() {
        // "\n\n" entirely within one chunk
        assert!(chunk_contains_event_boundary(b"abc\n\ndef", false));
        assert!(!chunk_contains_event_boundary(b"abc\ndef", false));
        assert!(!chunk_contains_event_boundary(b"", false));
    }

    #[test]
    fn account_event_bytes_single_event_under_cap() {
        // 6-byte event in one chunk, no delimiter inside.
        let (c, state) =
            account_event_bytes(b"abcdef", 0, EventBoundaryState::default(), 100).unwrap();
        assert_eq!(c, 6);
        assert!(!state.previous_line_ended);
    }

    #[test]
    fn account_event_bytes_intra_chunk_boundary_resets() {
        // First event "abc\n\n" (5 bytes accounted), then "def" starts next event.
        let (c, state) =
            account_event_bytes(b"abc\n\ndef", 0, EventBoundaryState::default(), 100).unwrap();
        // After the "\n\n" the counter resets, then 3 bytes of next event.
        assert_eq!(c, 3, "counter must track bytes AFTER the \\n\\n");
        assert!(!state.previous_line_ended);
    }

    #[test]
    fn account_event_bytes_cross_chunk_boundary_resets() {
        // Previous chunk ended with '\n' and we already saw 4 bytes of an
        // event; this chunk starts with '\n', closing the event. Then
        // "next_event" accumulates from scratch.
        let (c, state) = account_event_bytes(
            b"\nnext",
            4,
            EventBoundaryState {
                previous_line_ended: true,
                pending_cr: false,
            },
            100,
        )
        .unwrap();
        // After the cross-chunk "\n\n" the counter resets, then 4 bytes
        // of "next" accumulate.
        assert_eq!(c, 4);
        assert!(!state.previous_line_ended);
    }

    #[test]
    fn account_event_bytes_caps_oversized_event() {
        // Cap = 5 bytes. Chunk = "abcdefg" with no delimiter — should error.
        let err = account_event_bytes(b"abcdefg", 0, EventBoundaryState::default(), 5).unwrap_err();
        assert!(err > 5, "error must include exceeded byte count: got {err}");
    }

    #[test]
    fn account_event_bytes_no_false_positive_on_multi_event_chunk() {
        // Three small events in one chunk; cap larger than any single
        // event but smaller than total. Naive "add chunk.len() then reset"
        // would falsely flag. account_event_bytes resets per-event so the
        // chunk passes cleanly.
        let chunk = b"event1\n\nevent2\n\nevent3";
        // Cap = 10 bytes — each event is 6, total chunk is 22.
        let (c, state) = account_event_bytes(chunk, 0, EventBoundaryState::default(), 10).unwrap();
        // After the trailing "event3" (no closing "\n\n"), counter = 6.
        assert_eq!(c, 6);
        assert!(!state.previous_line_ended);
    }

    #[test]
    fn account_event_bytes_tracks_trailing_lf() {
        // Chunk ends with '\n' — next chunk must be told to look for cross
        // boundary.
        let (_c, state) =
            account_event_bytes(b"abc\n", 0, EventBoundaryState::default(), 100).unwrap();
        assert!(
            state.previous_line_ended,
            "must track a trailing line ending across chunks"
        );
    }

    #[test]
    fn account_event_bytes_resets_at_crlf_boundaries_across_chunks() {
        let (count, boundary_state) =
            account_event_bytes(b"data: 1234\r\n\r", 0, EventBoundaryState::default(), 20).unwrap();
        let (count, _) =
            account_event_bytes(b"\ndata: 5678\r\n\r\n", count, boundary_state, 20).unwrap();

        assert_eq!(count, 0);
    }

    #[test]
    fn account_event_bytes_counts_multiline_crlf_event_across_chunks() {
        let (count, boundary_state) =
            account_event_bytes(b"data: 1234\r\n", 0, EventBoundaryState::default(), 20).unwrap();
        let error = account_event_bytes(b"data: 5678\r\n\r\n", count, boundary_state, 20)
            .expect_err("one multiline SSE event must use one cumulative byte budget");

        assert!(error > 20);
    }

    /// SSE happy path through the full pipeline: server returns an
    /// `text/event-stream` response with multiple small events under the
    /// per-event cap. `post_message` must return `Sse(stream, _)` and the
    /// stream must yield at least one event without erroring.
    ///
    /// This guards against regressions in the per_event_capped_byte_stream
    /// state machine (scan + chunk_contains_event_boundary) when refactored.
    #[tokio::test]
    async fn sse_happy_path_yields_events_under_cap() {
        use futures::StreamExt;
        use rmcp::transport::streamable_http_client::StreamableHttpPostResponse as Resp;

        let server = MockServer::start().await;
        // 3 small SSE events well under the cap.
        let body = "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":1}\n\n\
                    data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":2}\n\n\
                    data: {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":3}\n\n";
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(body.as_bytes().to_vec(), "text/event-stream"),
            )
            .mount(&server)
            .await;

        let client = build(10 * 1024 * 1024);
        let uri: Arc<str> = format!("{}/mcp", server.uri()).into();
        let result = client
            .post_message(uri, jsonrpc_request(), None, None, HashMap::new())
            .await
            .expect("sse post_message must succeed");

        let mut stream = match result {
            Resp::Sse(s, _) => s,
            other => panic!("expected Sse variant, got: {other:?}"),
        };
        let mut event_count = 0usize;
        while let Some(item) = stream.next().await {
            let _sse = item.expect("each SSE event must parse cleanly under cap");
            event_count += 1;
            if event_count >= 3 {
                break;
            }
        }
        assert!(event_count >= 1, "must yield at least one SSE event");
    }

    #[tokio::test]
    async fn adapter_forwards_legacy_session_ids_in_both_directions() {
        use rmcp::transport::streamable_http_client::StreamableHttpPostResponse as Resp;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(|request: &wiremock::Request| {
                assert_eq!(
                    request
                        .headers
                        .get("mcp-session-id")
                        .and_then(|value| value.to_str().ok()),
                    Some("legacy-session"),
                    "legacy upstream requests must forward Mcp-Session-Id"
                );
                ResponseTemplate::new(200)
                    .insert_header("Mcp-Session-Id", "legacy-session")
                    .set_body_raw(
                        br#"{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","tools":[],"ttlMs":0,"cacheScope":"private"}}"#
                            .to_vec(),
                        "application/json",
                    )
            })
            .mount(&server)
            .await;

        let client = build(1024 * 1024);
        let uri: Arc<str> = format!("{}/mcp", server.uri()).into();
        let response = client
            .post_message(
                uri,
                jsonrpc_request(),
                Some(Arc::from("legacy-session")),
                None,
                HashMap::new(),
            )
            .await
            .expect("session-aware post succeeds");

        let Resp::Json(_, session_id) = response else {
            panic!("expected JSON response");
        };
        assert_eq!(session_id.as_deref(), Some("legacy-session"));
    }

    #[test]
    fn chunk_contains_event_boundary_cross_chunk() {
        // Previous chunk ended with '\n' and this chunk starts with '\n'.
        // Without the prev-state flag the windowed scan would miss this.
        assert!(chunk_contains_event_boundary(b"\nrest", true));
        // Prev '\n' but next chunk doesn't start with '\n': no boundary.
        assert!(!chunk_contains_event_boundary(b"rest", true));
        // No prev '\n', chunk starts with '\n' but no in-chunk "\n\n": OK.
        assert!(!chunk_contains_event_boundary(b"\nrest", false));
    }

    async fn post_to_rejecting_upstream(
        body: ResponseTemplate,
        message: ClientJsonRpcMessage,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<reqwest::Error>> {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/mcp"))
            .respond_with(body)
            .mount(&server)
            .await;
        build(1024)
            .post_message(
                format!("{}/mcp", server.uri()).into(),
                message,
                None,
                None,
                HashMap::new(),
            )
            .await
    }

    fn rejection_json(response: StreamableHttpPostResponse) -> Value {
        let StreamableHttpPostResponse::Json(message, _) = response else {
            panic!("request rejection must become a JSON-RPC error: {response:?}");
        };
        serde_json::to_value(message).expect("serialize response")
    }

    #[tokio::test]
    async fn plain_400_on_tool_call_becomes_invalid_params_without_echoing_body() {
        let response = post_to_rejecting_upstream(
            ResponseTemplate::new(400)
                .set_body_raw(b"Bearer top-secret <html>bad</html>".to_vec(), "text/html"),
            jsonrpc_request_with_method("tools/call"),
        )
        .await
        .expect("a 400 tool call rejection is a JSON-RPC error, not a transport failure");

        let value = rejection_json(response);
        assert_eq!(value.get("id"), Some(&serde_json::json!(1)));
        assert_eq!(
            value.pointer("/error/code").and_then(Value::as_i64),
            Some(i64::from(rmcp::model::ErrorCode::INVALID_PARAMS.0))
        );
        assert_eq!(
            value
                .pointer("/error/data/http_status")
                .and_then(Value::as_u64),
            Some(400)
        );
        let message = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .expect("error message");
        assert!(message.contains("HTTP 400 Bad Request"), "{message}");
        assert!(!message.contains("top-secret"), "{message}");
        assert!(!message.contains("<html>"), "{message}");
    }

    #[tokio::test]
    async fn structured_400_keeps_the_upstream_explanation() {
        let response = post_to_rejecting_upstream(
            ResponseTemplate::new(400).set_body_json(serde_json::json!({
                "error": {
                    "code": 400,
                    "message": "Invalid JSON payload received. Unknown name \"timeMin\"",
                    "status": "INVALID_ARGUMENT"
                }
            })),
            jsonrpc_request_with_method("tools/call"),
        )
        .await
        .expect("structured 400 is a JSON-RPC error");

        let value = rejection_json(response);
        let message = value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .expect("error message");
        assert!(message.contains("Unknown name \"timeMin\""), "{message}");
        assert_eq!(
            value.pointer("/error/code").and_then(Value::as_i64),
            Some(i64::from(rmcp::model::ErrorCode::INVALID_PARAMS.0))
        );
    }

    #[tokio::test]
    async fn id_less_jsonrpc_400_is_recorrelated_with_its_own_code() {
        let response = post_to_rejecting_upstream(
            ResponseTemplate::new(422).set_body_json(serde_json::json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": {"code": -32602, "message": "timeMin is not a known argument"}
            })),
            jsonrpc_request_with_method("tools/call"),
        )
        .await
        .expect("id-less JSON-RPC rejection is a JSON-RPC error");

        let value = rejection_json(response);
        assert_eq!(value.get("id"), Some(&serde_json::json!(1)));
        assert_eq!(
            value.pointer("/error/message").and_then(Value::as_str),
            Some("timeMin is not a known argument")
        );
    }

    #[tokio::test]
    async fn session_and_lifecycle_400s_stay_transport_failures() {
        let session_hint = post_to_rejecting_upstream(
            ResponseTemplate::new(400).set_body_string("Bad Request: No valid session ID provided"),
            jsonrpc_request_with_method("tools/call"),
        )
        .await
        .expect_err("a session hint must stay a transport failure for session recovery");
        assert!(session_hint.to_string().contains("no valid session id"));

        for lifecycle in ["initialize", "server/discover"] {
            let error = post_to_rejecting_upstream(
                ResponseTemplate::new(400).set_body_string("Bad Request"),
                jsonrpc_request_with_method(lifecycle),
            )
            .await
            .expect_err("lifecycle rejections must stay transport failures");
            assert!(
                error.to_string().contains("HTTP 400"),
                "{lifecycle}: {error}"
            );
        }

        let server_error = post_to_rejecting_upstream(
            ResponseTemplate::new(503).set_body_string("unavailable"),
            jsonrpc_request_with_method("tools/call"),
        )
        .await
        .expect_err("server errors are not request rejections");
        assert!(server_error.to_string().contains("503"));
    }
}
