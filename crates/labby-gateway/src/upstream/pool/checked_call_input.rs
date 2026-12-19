//! MRTR input forwarding for Code Mode upstream tool calls.
//!
//! A Code Mode `callTool` reaches upstreams over the pooled connection, which
//! never fulfils `input_required` itself. When the run's surface installed an
//! input broker, the call advertises the caller's elicitation capability for
//! that one request, forwards each `input_required` round to a person through
//! [`labby_codemode::RunInput`], and retries with the answers and the
//! upstream's own `requestState`. Each round is an ordinary upstream request
//! bounded by the pool's request timeout; the human wait between rounds pauses
//! the run's Code Mode budget instead.

use std::time::{Duration, Instant};

use labby_codemode::{CodeModeInputError, CodeModeInputRequests, RunInput};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities,
    ElicitationCapability, InputRequests, InputResponses, RequestMetaObject,
};
use rmcp::service::{Peer, PeerRequestOptions};
use rmcp::{RoleClient, ServiceError};
use serde_json::Value;

use super::super::types::UpstreamCapability;
use super::UpstreamPool;
use super::capability_call::{CapabilityCallError, timed_capability_call};
use super::helpers::estimate_call_tool_response_size;
use super::logging::UpstreamRequestLog;
use super::tool_call_cancel::call_tool_once_with_options_cancel_aware;
use super::tools_call::{
    is_tool_header_mismatch, record_header_mismatch, record_header_retry, refresh_tool_header_cache,
};

/// Rounds one Code Mode call may drive. Matches rmcp's client default.
pub(crate) const MAX_CODE_MODE_INPUT_ROUNDS: usize = rmcp::model::DEFAULT_MRTR_MAX_ROUNDS;
/// Backoff for a state-only round (no requests, only `requestState`).
const STATE_ONLY_BACKOFF: [Duration; 4] = [
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(250),
];

/// Why a Code Mode call with input forwarding failed.
#[derive(Debug)]
pub(crate) enum InputCallError {
    Capability(CapabilityCallError),
    Input(CodeModeInputError),
    /// The upstream asked for input but this run has no way to deliver it.
    InputUnsupported,
}

/// Request options that advertise the elicitation modes the broker can
/// deliver, plus the caller's extension and experimental capabilities
/// (projected like the pooled proxy path, Tasks withheld). Sampling and roots
/// are never offered on this path.
fn request_meta(input: &RunInput) -> Option<RequestMetaObject> {
    let declared = input.client_capabilities()?;
    let elicitation = declared
        .get("elicitation")
        .cloned()
        .and_then(|value| serde_json::from_value::<ElicitationCapability>(value).ok());
    let mut passthrough = ClientCapabilities::default();
    passthrough.extensions = declared
        .get("extensions")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok());
    passthrough.experimental = declared
        .get("experimental")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok());
    let passthrough = super::pooled_client_capabilities(passthrough);
    if elicitation.is_none()
        && passthrough.extensions.is_none()
        && passthrough.experimental.is_none()
    {
        return None;
    }
    let mut capabilities = passthrough;
    capabilities.elicitation = elicitation;
    let mut meta = RequestMetaObject::default();
    meta.set_client_capabilities(capabilities);
    Some(meta)
}

fn request_options(meta: Option<&RequestMetaObject>) -> PeerRequestOptions {
    match meta {
        Some(meta) => PeerRequestOptions::no_options().with_meta(meta.clone()),
        None => PeerRequestOptions::no_options(),
    }
}

/// Namespace upstream input keys so keys stay unique for the whole run (MCP
/// task input keys may never be reused) and parallel calls cannot collide.
fn namespaced_requests(
    key_prefix: &str,
    round: usize,
    requests: &InputRequests,
) -> Result<(CodeModeInputRequests, Vec<(String, String)>), CapabilityCallError> {
    let mut forwarded = CodeModeInputRequests::new();
    let mut keys = Vec::with_capacity(requests.len());
    for (key, request) in requests {
        let value =
            serde_json::to_value(request).map_err(|error| CapabilityCallError::Protocol {
                message: format!("upstream input request `{key}` could not be encoded: {error}"),
            })?;
        let forwarded_key = format!("{key_prefix}.r{round}.{key}");
        forwarded.insert(forwarded_key.clone(), value);
        keys.push((forwarded_key, key.clone()));
    }
    Ok((forwarded, keys))
}

fn restore_keys(
    keys: &[(String, String)],
    mut answers: serde_json::Map<String, Value>,
) -> InputResponses {
    keys.iter()
        .filter_map(|(forwarded, original)| {
            answers
                .remove(forwarded)
                .map(|answer| (original.clone(), answer))
        })
        .collect()
}

fn call_once_with_header_recovery<'a>(
    pool: &'a UpstreamPool,
    peer: &'a Peer<RoleClient>,
    upstream_name: &'a str,
    params: CallToolRequestParams,
    meta: Option<RequestMetaObject>,
) -> impl Future<Output = Result<CallToolResponse, ServiceError>> + Send + 'a {
    // Boxed like the other header-recovery paths to keep nested RPC state off
    // the caller's polling stack.
    Box::pin(async move {
        let attempt = Instant::now();
        match call_tool_once_with_options_cancel_aware(
            peer,
            upstream_name,
            params.clone(),
            request_options(meta.as_ref()),
        )
        .await
        {
            Err(error) if is_tool_header_mismatch(&error) => {
                record_header_mismatch(pool, upstream_name);
                refresh_tool_header_cache(pool, peer, upstream_name, attempt).await?;
                let result = call_tool_once_with_options_cancel_aware(
                    peer,
                    upstream_name,
                    params,
                    request_options(meta.as_ref()),
                )
                .await;
                record_header_retry(pool, upstream_name, &result);
                result
            }
            result => result,
        }
    })
}

/// Drive one Code Mode tool call, forwarding `input_required` rounds through
/// `input`, whose key prefix must be unique per call within the run. Without
/// an input handle an `input_required` answer fails as unsupported.
#[allow(clippy::too_many_arguments)]
pub(super) async fn call_tool_with_input(
    pool: &UpstreamPool,
    upstream_name: &str,
    peer: &Peer<RoleClient>,
    mut params: CallToolRequestParams,
    subject: Option<&str>,
    event: UpstreamRequestLog<'_>,
    input: Option<(&RunInput, &str)>,
) -> Result<CallToolResult, InputCallError> {
    let meta = input.and_then(|(input, _)| request_meta(input));
    let timeout_ms = pool.request_timeout.as_millis();
    let mut state_only_rounds = 0_usize;
    for round in 0..MAX_CODE_MODE_INPUT_ROUNDS {
        let response = timed_capability_call(
            pool,
            upstream_name,
            UpstreamCapability::Tools,
            event,
            Instant::now(),
            call_once_with_header_recovery(pool, peer, upstream_name, params.clone(), meta.clone()),
            estimate_call_tool_response_size,
            subject,
            |error| format!("upstream call failed: {error}"),
            format!("upstream call timed out after {timeout_ms}ms"),
        )
        .await
        .map_err(InputCallError::Capability)?;
        let (required, input, key_prefix) = match (response, input) {
            (CallToolResponse::Complete(result), _) => return Ok(result),
            (CallToolResponse::InputRequired(_), None) => {
                return Err(InputCallError::InputUnsupported);
            }
            (CallToolResponse::InputRequired(required), Some((input, key_prefix))) => {
                (required, input, key_prefix)
            }
            (CallToolResponse::Task(_), _) => {
                return Err(InputCallError::Capability(CapabilityCallError::Protocol {
                    message:
                        "upstream returned a task for a Code Mode call that did not ask for one"
                            .into(),
                }));
            }
            (_, _) => {
                return Err(InputCallError::Capability(CapabilityCallError::Protocol {
                    message: "upstream returned an unknown tools/call result type".into(),
                }));
            }
        };
        let requests = required.input_requests.unwrap_or_default();
        if requests.is_empty() && required.request_state.is_none() {
            return Err(InputCallError::Capability(CapabilityCallError::Protocol {
                message: "upstream input_required carried neither inputRequests nor requestState"
                    .into(),
            }));
        }
        let answers = if requests.is_empty() {
            // State-only round: the upstream is still working on its side.
            let backoff = STATE_ONLY_BACKOFF[state_only_rounds.min(STATE_ONLY_BACKOFF.len() - 1)];
            state_only_rounds += 1;
            tokio::time::sleep(backoff).await;
            InputResponses::new()
        } else {
            state_only_rounds = 0;
            let (forwarded, keys) = namespaced_requests(key_prefix, round, &requests)
                .map_err(InputCallError::Capability)?;
            tracing::info!(
                surface = "dispatch",
                service = "code_mode",
                action = "codemode.input.forward",
                upstream = upstream_name,
                round,
                request_count = keys.len(),
                "forwarding upstream input request"
            );
            let answers = input
                .request(forwarded)
                .await
                .map_err(InputCallError::Input)?;
            restore_keys(&keys, answers)
        };
        params.input_responses = (!answers.is_empty()).then_some(answers);
        params.request_state = required.request_state;
    }
    Err(InputCallError::Capability(
        CapabilityCallError::InputRequiredRoundsExceeded {
            message: format!(
                "upstream `{upstream_name}` still required input after {MAX_CODE_MODE_INPUT_ROUNDS} rounds"
            ),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{
        BooleanSchema, ElicitRequest, ElicitRequestParams, ElicitationSchema, InputRequest,
        PrimitiveSchemaDefinition,
    };

    fn confirm_request() -> InputRequest {
        let schema = ElicitationSchema::builder()
            .required_property(
                "confirm",
                PrimitiveSchemaDefinition::Boolean(BooleanSchema::default()),
            )
            .build()
            .unwrap();
        InputRequest::Elicitation(ElicitRequest::new(
            ElicitRequestParams::FormElicitationParams {
                meta: None,
                message: "Proceed?".into(),
                requested_schema: schema,
            },
        ))
    }

    #[test]
    fn keys_are_namespaced_per_call_and_round_and_restored() {
        let requests = InputRequests::from([("confirm".to_string(), confirm_request())]);
        let (forwarded, keys) = namespaced_requests("cm7", 2, &requests).unwrap();
        assert!(forwarded.contains_key("cm7.r2.confirm"));
        assert_eq!(
            forwarded["cm7.r2.confirm"]["method"],
            serde_json::json!("elicitation/create")
        );
        let mut answers = serde_json::Map::new();
        answers.insert(
            "cm7.r2.confirm".into(),
            serde_json::json!({"action": "accept", "content": {"confirm": true}}),
        );
        answers.insert("unrelated".into(), serde_json::json!({}));
        let restored = restore_keys(&keys, answers);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored["confirm"]["action"], "accept");
    }
}
