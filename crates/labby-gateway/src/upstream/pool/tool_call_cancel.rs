//! `tools/call` that tells the upstream to stop when the caller withdraws.
//!
//! rmcp 3.7's `Peer::call_tool` convenience methods cancel abandoned requests
//! with a best-effort `try_send`. A full peer queue can discard that notification.
//! Low-level `RequestHandle` and typed raw-response calls have no drop guard.
//! Labby retains this guard because tool calls can run remote side effects:
//! delivery waits for a transport flush, has a fixed deadline, and logs failure.
//!
//! Resource reads and prompt gets already use rmcp's guarded convenience
//! methods. The relay path retains separate cancellation because it must also
//! correlate request IDs and obtain Labby's cancellation-token acknowledgement.
//!
//! The guard fires on *any* early drop, not just caller cancellation: a local
//! deadline elapsing, or the surrounding task being dropped, both leave the
//! upstream working on a result nobody will read, and both deserve the same
//! notification.

use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResponse, CallToolResult,
    CancelledNotificationParam, ClientRequest, RequestId, ServerResult,
};
use rmcp::service::{Peer, PeerRequestOptions};
use rmcp::{RoleClient, ServiceError};

use super::pooled_progress::ProgressRoute;
use super::relay_cancellation::CANCELLATION_DELIVERY_TIMEOUT;

/// Reason string sent upstream when the in-flight call is abandoned.
const CANCEL_REASON: &str = "downstream caller cancelled the request";

/// Sends `notifications/cancelled` for an in-flight request unless disarmed.
///
/// Armed for exactly the window between the request reaching the wire and its
/// response arriving, so a completed call never emits a spurious cancellation.
pub struct CancelUpstreamOnDrop {
    /// `None` once disarmed — the response arrived and nothing needs cancelling.
    peer: Option<Peer<RoleClient>>,
    upstream: String,
    id: RequestId,
}

impl CancelUpstreamOnDrop {
    #[must_use]
    pub fn armed(peer: Peer<RoleClient>, upstream: &str, id: RequestId) -> Self {
        Self {
            peer: Some(peer),
            upstream: upstream.to_string(),
            id,
        }
    }

    pub fn disarm(&mut self) {
        self.peer = None;
    }
}

impl Drop for CancelUpstreamOnDrop {
    fn drop(&mut self) {
        let Some(peer) = self.peer.take() else {
            return;
        };
        // `Drop` cannot await, so delivery is detached — but it must be
        // *bounded*. `notify_cancelled` resolves only once the transport has
        // flushed, so a wedged upstream (a stdio child that stopped draining
        // its stdin — precisely the failure that motivated this code) would
        // otherwise park a task holding a `Peer` clone forever, one per
        // cancelled call, with no ceiling on how many accumulate.
        //
        // `try_current` rather than `tokio::spawn`: this guard is dropped
        // wherever its future is dropped, including runtime teardown, and
        // `tokio::spawn` panics with no reactor. A cancellation we cannot send
        // because the runtime is going away is one the upstream connection is
        // about to lose anyway.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let upstream = std::mem::take(&mut self.upstream);
        let id = self.id.clone();
        runtime.spawn(async move {
            let delivery = peer.notify_cancelled(CancelledNotificationParam::new(
                Some(id.clone()),
                Some(CANCEL_REASON.to_string()),
            ));
            // Whether the upstream was actually told is the question an
            // operator asks when a tool appears to have run twice, so record
            // every outcome rather than discarding the result.
            match tokio::time::timeout(CANCELLATION_DELIVERY_TIMEOUT, delivery).await {
                Ok(Ok(())) => tracing::debug!(
                    upstream = %upstream,
                    request_id = ?id,
                    action = "tool.cancel.notify",
                    outcome = "sent",
                    "told upstream to cancel the abandoned request"
                ),
                Ok(Err(error)) => tracing::warn!(
                    upstream = %upstream,
                    request_id = ?id,
                    action = "tool.cancel.notify",
                    outcome = "failed",
                    error = %error,
                    "could not tell upstream to cancel the abandoned request"
                ),
                Err(_) => tracing::warn!(
                    upstream = %upstream,
                    request_id = ?id,
                    action = "tool.cancel.notify",
                    outcome = "timeout",
                    "timed out telling upstream to cancel the abandoned request"
                ),
            }
        });
    }
}

/// Issue one `tools/call` and hold a cancel-on-drop guard over the response
/// wait.
///
/// The guard's arming window is deliberately zero-width: the last await before
/// the handle exists is rmcp's cancel-safe `tx.send`, so a drop there delivers
/// nothing to cancel, and the guard is constructed synchronously after it.
async fn guarded_call_tool(
    peer: &Peer<RoleClient>,
    upstream: &str,
    params: CallToolRequestParams,
) -> Result<ServerResult, ServiceError> {
    guarded_call_tool_with_options(
        peer,
        upstream,
        params,
        PeerRequestOptions::no_options(),
        None,
    )
    .await
}

async fn guarded_call_tool_with_options(
    peer: &Peer<RoleClient>,
    upstream: &str,
    params: CallToolRequestParams,
    options: PeerRequestOptions,
    progress: Option<&ProgressRoute>,
) -> Result<ServerResult, ServiceError> {
    let handle = peer
        .send_request_with_option(
            ClientRequest::CallToolRequest(CallToolRequest::new(params)),
            options,
        )
        .await?;
    let _progress = progress.map(|route| route.listen(handle.progress_token.clone()));

    let mut guard = CancelUpstreamOnDrop::armed(handle.peer.clone(), upstream, handle.id.clone());
    let result = handle.await_response().await;
    // Disarm on every terminal outcome, errors included: an upstream that
    // already answered — even with a failure — has nothing left to cancel.
    guard.disarm();
    result
}

/// Cancel-aware equivalent of rmcp's `Peer::call_tool`.
///
/// `Peer::call_tool` is a single `tools/call` round trip (the MRTR round-driving
/// loop lives on `RunningService`, which the pool never holds), so one guard
/// covers it exactly.
pub(super) async fn call_tool_cancel_aware(
    peer: &Peer<RoleClient>,
    upstream: &str,
    params: CallToolRequestParams,
) -> Result<CallToolResult, ServiceError> {
    match guarded_call_tool(peer, upstream, params).await? {
        ServerResult::CallToolResult(result) => Ok(result),
        _ => Err(ServiceError::UnexpectedResponse),
    }
}

/// Cancel-aware equivalent of rmcp's `Peer::call_tool_once`.
///
/// Single-shot: MRTR `input_required` and task results are preserved for the
/// caller to drive rather than resolved here.
pub(super) async fn call_tool_once_cancel_aware(
    peer: &Peer<RoleClient>,
    upstream: &str,
    params: CallToolRequestParams,
) -> Result<CallToolResponse, ServiceError> {
    call_tool_response(guarded_call_tool(peer, upstream, params).await?)
}

/// [`call_tool_once_cancel_aware`] with explicit request options.
///
/// Code Mode uses this to advertise the caller's input capabilities for one
/// call: rmcp overwrites `_meta` client capabilities from the connection's
/// handshake unless the request options carry them.
pub(super) async fn call_tool_once_with_options_cancel_aware(
    peer: &Peer<RoleClient>,
    upstream: &str,
    params: CallToolRequestParams,
    options: PeerRequestOptions,
    progress: Option<&ProgressRoute>,
) -> Result<CallToolResponse, ServiceError> {
    call_tool_response(
        guarded_call_tool_with_options(peer, upstream, params, options, progress).await?,
    )
}

/// Map one `tools/call` answer onto [`CallToolResponse`].
///
/// SEP-2663 Tasks results become [`CallToolResponse::Task`]. A files
/// extension upload request in the draft's older wire shape (`resultType:
/// "upload_required"` with top-level `uploads`) becomes the `input_required`
/// shape with the targets under `_meta["io.modelcontextprotocol/files"]`,
/// which is what the rest of Labby handles and what it sends on to callers.
pub(super) fn call_tool_response(result: ServerResult) -> Result<CallToolResponse, ServiceError> {
    match result {
        ServerResult::CallToolResult(result) => Ok(CallToolResponse::Complete(result)),
        ServerResult::InputRequiredResult(result) => Ok(CallToolResponse::InputRequired(result)),
        ServerResult::CreateTaskResult(result) => Ok(CallToolResponse::Task(result)),
        ServerResult::CustomResult(custom) => upload_required_as_input_required(custom.0)
            .map(CallToolResponse::InputRequired)
            .ok_or(ServiceError::UnexpectedResponse),
        _ => Err(ServiceError::UnexpectedResponse),
    }
}

/// Rewrite an `upload_required` result as an `input_required` one. `None`
/// for any other custom result. The upload list is moved, not checked here:
/// the files extension validates the targets of both shapes the same way.
pub(crate) fn upload_required_as_input_required(
    value: serde_json::Value,
) -> Option<rmcp::model::InputRequiredResult> {
    let serde_json::Value::Object(mut object) = value else {
        return None;
    };
    if object.get("resultType").and_then(serde_json::Value::as_str) != Some("upload_required") {
        return None;
    }
    let uploads = object.remove("uploads").unwrap_or(serde_json::Value::Null);
    let mut meta = match object.remove("_meta") {
        Some(serde_json::Value::Object(meta)) => meta,
        None | Some(serde_json::Value::Null) => serde_json::Map::new(),
        Some(_) => return None,
    };
    let files = meta
        .entry(super::extensions::FILES_EXTENSION_ID)
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    let serde_json::Value::Object(files) = files else {
        return None;
    };
    // A result carrying both shapes is ambiguous; keep only the newer one.
    files.entry("uploads").or_insert(uploads);
    let mut rewritten = serde_json::Map::new();
    rewritten.insert("resultType".into(), "input_required".into());
    if let Some(state) = object
        .remove("requestState")
        .filter(|state| !state.is_null())
    {
        rewritten.insert("requestState".into(), state);
    }
    if let Some(requests) = object
        .remove("inputRequests")
        .filter(|value| !value.is_null())
    {
        rewritten.insert("inputRequests".into(), requests);
    }
    rewritten.insert("_meta".into(), serde_json::Value::Object(meta));
    serde_json::from_value(serde_json::Value::Object(rewritten)).ok()
}

#[cfg(test)]
#[allow(clippy::panic)]
mod upload_required_tests {
    use rmcp::model::ServerResult;
    use serde_json::json;

    use super::{call_tool_response, upload_required_as_input_required};
    use rmcp::model::CallToolResponse;

    const FILES: &str = "io.modelcontextprotocol/files";

    #[test]
    fn the_older_upload_request_shape_parses_as_a_custom_result_and_is_rewritten() {
        let wire = json!({
            "resultType": "upload_required",
            "uploads": [{"fileId": "f", "path": "/storage/k", "credentials": "omit"}],
            "requestState": "state-1"
        });
        let parsed: ServerResult = serde_json::from_value(wire).expect("server result");
        let CallToolResponse::InputRequired(result) =
            call_tool_response(parsed).expect("an upload request")
        else {
            panic!("expected input_required");
        };
        assert_eq!(result.request_state.as_deref(), Some("state-1"));
        assert!(result.input_requests.is_none());
        let meta = result.meta.expect("meta");
        assert_eq!(
            meta.0[FILES]["uploads"][0]["path"],
            json!("/storage/k"),
            "targets move under _meta"
        );
    }

    #[test]
    fn the_newer_shape_is_unchanged_and_wins_when_both_appear() {
        let both = upload_required_as_input_required(json!({
            "resultType": "upload_required",
            "uploads": [{"fileId": "old"}],
            "requestState": "s",
            "_meta": {FILES: {"uploads": [{"fileId": "new"}]}, "other": 1}
        }))
        .expect("rewritten");
        let meta = both.meta.expect("meta");
        assert_eq!(meta.0[FILES]["uploads"][0]["fileId"], json!("new"));
        assert_eq!(meta.0["other"], json!(1));

        let modern: ServerResult = serde_json::from_value(json!({
            "resultType": "input_required",
            "requestState": "s",
            "_meta": {FILES: {"uploads": [{"fileId": "f"}]}}
        }))
        .unwrap();
        assert!(matches!(
            call_tool_response(modern),
            Ok(CallToolResponse::InputRequired(_))
        ));
    }

    #[test]
    fn a_stateless_upload_request_and_other_custom_results_are_unexpected() {
        // rmcp refuses an input_required result with neither inputRequests
        // nor requestState, so an upload request without a state fails the
        // call as an unexpected response, before any target is used.
        assert!(
            upload_required_as_input_required(json!({
                "resultType": "upload_required", "uploads": [], "requestState": null
            }))
            .is_none()
        );
        assert!(
            upload_required_as_input_required(json!({"resultType": "something_else"})).is_none()
        );
        assert!(upload_required_as_input_required(json!([1])).is_none());
    }
}
