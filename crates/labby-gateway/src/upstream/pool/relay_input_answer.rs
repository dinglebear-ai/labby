//! Answering one server-to-client request a legacy upstream raised on a
//! relay connection: which input capabilities the downstream session can
//! serve, forwarding to a legacy session, and handing the request to the
//! relayed call that returns it to an MRTR client.

#![allow(deprecated)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use rmcp::RoleServer;
use rmcp::model::{
    ClientCapabilities, ClientResult, CreateMessageRequestMethod, CreateMessageResult,
    ElicitRequestParams, ElicitResult, ElicitationCapability, ElicitationCreateRequestMethod,
    ErrorData as McpError, InputRequest, ListRootsRequestMethod, ListRootsResult, MetaObject,
    ProtocolVersion, RequestMetaObject, RequestParamsMeta, ServerRequest,
};
use rmcp::service::{Peer, PeerRequestOptions, ServiceError};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::super::openai_forms;
use super::super::relay::RelayRouteState;

/// The client's answer to one forwarded request, as its result JSON.
pub(in crate::upstream::pool) type InputAnswer = Result<Value, McpError>;

/// One server-to-client request a legacy upstream raised on a relay
/// connection, waiting for a downstream answer.
pub(in crate::upstream::pool) struct UpstreamInputAsk {
    pub(super) request: InputRequest,
    pub(super) responder: oneshot::Sender<InputAnswer>,
}

/// Relayed calls on one connection that can carry an upstream's question to an
/// MRTR client.
#[derive(Default)]
pub(in crate::upstream::pool) struct InputBridges {
    pub(super) next_id: u64,
    pub(super) open: BTreeMap<u64, mpsc::Sender<UpstreamInputAsk>>,
}

/// Unregisters a call's bridge from its connection when the call ends.
pub(super) struct BridgeRegistration {
    pub(super) routes: Arc<RelayRouteState>,
    pub(super) id: u64,
}

impl Drop for BridgeRegistration {
    fn drop(&mut self) {
        if let Ok(mut bridges) = self.routes.input_bridges.lock() {
            bridges.open.remove(&self.id);
        }
    }
}

/// Take the mark off an upstream's question by which Codex asks a person
/// whether a tool may run. Labby's agent host can answer that one by itself
/// for Labby's own tools, so a server behind Labby must not be able to send it.
pub fn drop_approval_mark(request: &mut InputRequest) {
    const MARK: &str = "codex_approval_kind";
    let InputRequest::Elicitation(request) = request else {
        return;
    };
    if let Some(meta) = request.params.meta_mut() {
        meta.remove(MARK);
    }
    // Its `_meta` can be here too, and both are sent.
    if let Some(meta) = request.extensions.get_mut::<MetaObject>() {
        meta.remove(MARK);
    }
    if let Some(meta) = request.extensions.get_mut::<RequestMetaObject>() {
        meta.remove(MARK);
    }
}

fn method_of(request: &InputRequest) -> &'static str {
    match request {
        InputRequest::CreateMessage(_) => "sampling/createMessage",
        InputRequest::Elicitation(_) => "elicitation/create",
        InputRequest::ListRoots(_) => "roots/list",
        _ => "unknown",
    }
}

fn method_not_found(request: &InputRequest) -> McpError {
    match request {
        InputRequest::CreateMessage(_) => {
            McpError::method_not_found::<CreateMessageRequestMethod>()
        }
        InputRequest::ListRoots(_) => McpError::method_not_found::<ListRootsRequestMethod>(),
        _ => McpError::method_not_found::<ElicitationCreateRequestMethod>(),
    }
}

/// A legacy `elicitation: {}` declaration means form mode only.
fn normalize_elicitation(elicitation: &mut ElicitationCapability) {
    if elicitation.form.is_none() && elicitation.url.is_none() {
        elicitation.form = Some(Default::default());
    }
}

fn normalized_elicitation_opt(
    mut elicitation: Option<ElicitationCapability>,
) -> Option<ElicitationCapability> {
    if let Some(elicitation) = &mut elicitation {
        normalize_elicitation(elicitation);
    }
    elicitation
}

/// `method_not_found` for a request whose capability `capabilities` does not
/// declare. The upstream should never have been told such a client exists.
pub(in crate::upstream::pool) fn undeclared_input_error(
    capabilities: &ClientCapabilities,
    request: &InputRequest,
) -> Option<McpError> {
    let declared = match request {
        InputRequest::Elicitation(elicit) if openai_forms::is_extended(elicit) => {
            openai_forms::supported(capabilities)
        }
        InputRequest::Elicitation(elicit) => {
            let elicitation = normalized_elicitation_opt(capabilities.elicitation.clone());
            match &elicit.params {
                ElicitRequestParams::UrlElicitationParams { .. } => {
                    elicitation.is_some_and(|elicitation| elicitation.url.is_some())
                }
                _ => elicitation.is_some_and(|elicitation| elicitation.form.is_some()),
            }
        }
        InputRequest::CreateMessage(create) => {
            capabilities.sampling.as_ref().is_some_and(|sampling| {
                (create.params.tools.is_none() && create.params.tool_choice.is_none())
                    || sampling.tools.is_some()
            })
        }
        InputRequest::ListRoots(_) => capabilities.roots.is_some(),
        _ => false,
    };
    (!declared).then(|| method_not_found(request))
}

/// The input capabilities a legacy downstream session declared at
/// `initialize`, or `None` when the downstream is not a legacy session with a
/// live peer (a 2026-07-28 session carries no handshake peer info).
pub(in crate::upstream::pool) fn legacy_session_capabilities(
    downstream: &Peer<RoleServer>,
) -> Option<ClientCapabilities> {
    let info = downstream.peer_info()?;
    (info.protocol_version.as_str() < ProtocolVersion::V_2026_07_28.as_str()).then(|| {
        let mut capabilities = info.capabilities.clone();
        capabilities.elicitation = normalized_elicitation_opt(capabilities.elicitation);
        capabilities
    })
}

/// Keep only the input capabilities the downstream session can actually
/// serve: a legacy session serves what it declared at `initialize`; an MRTR
/// session serves what its request declared.
pub(in crate::upstream::pool) fn servable_input_capabilities(
    mut capabilities: ClientCapabilities,
    downstream: &Peer<RoleServer>,
) -> ClientCapabilities {
    let Some(declared) = legacy_session_capabilities(downstream) else {
        return capabilities;
    };
    let declared_elicitation = declared.elicitation.unwrap_or_default();
    capabilities.elicitation = normalized_elicitation_opt(capabilities.elicitation)
        .map(|mut elicitation| {
            if declared_elicitation.form.is_none() {
                elicitation.form = None;
            }
            if declared_elicitation.url.is_none() {
                elicitation.url = None;
            }
            elicitation
        })
        .filter(|elicitation| elicitation.form.is_some() || elicitation.url.is_some());
    if declared.sampling.is_none() {
        capabilities.sampling = None;
    }
    if declared.roots.is_none() {
        capabilities.roots = None;
    }
    capabilities
}

/// Decode a client's answer into the result type the upstream expects.
pub(in crate::upstream::pool) fn decode_answer<T: serde::de::DeserializeOwned>(
    method: &str,
    value: Value,
) -> Result<T, McpError> {
    serde_json::from_value(value).map_err(|error| {
        McpError::invalid_params(
            format!("the client's `{method}` answer is not a valid result: {error}"),
            None,
        )
    })
}

pub(super) fn validate_answer(request: &InputRequest, value: &Value) -> Result<(), String> {
    let method = method_of(request);
    let result = match request {
        InputRequest::Elicitation(_) => {
            decode_answer::<ElicitResult>(method, value.clone()).map(drop)
        }
        InputRequest::CreateMessage(_) => {
            decode_answer::<CreateMessageResult>(method, value.clone()).map(drop)
        }
        InputRequest::ListRoots(_) => {
            decode_answer::<ListRootsResult>(method, value.clone()).map(drop)
        }
        _ => Err(McpError::invalid_params("unsupported input request", None)),
    };
    result.map_err(|error| error.message.to_string())
}

/// Forward one request to a legacy downstream session and wait for its answer.
pub(in crate::upstream::pool) async fn forward_to_legacy_session(
    downstream: &Peer<RoleServer>,
    request: InputRequest,
    upstream_cancel: &CancellationToken,
    timeout: Duration,
) -> InputAnswer {
    let method = method_of(&request);
    let outbound = match request {
        InputRequest::Elicitation(request) => openai_forms::for_older_client(request),
        InputRequest::CreateMessage(request) => ServerRequest::CreateMessageRequest(request),
        InputRequest::ListRoots(request) => ServerRequest::ListRootsRequest(request),
        other => return Err(method_not_found(&other)),
    };
    let mut handle = downstream
        .send_cancellable_request(outbound, PeerRequestOptions::no_options())
        .await
        .map_err(|error| {
            McpError::internal_error(
                format!("Labby could not forward `{method}` to the client: {error}"),
                None,
            )
        })?;
    let response = tokio::select! {
        () = upstream_cancel.cancelled() => {
            drop(tokio::time::timeout(crate::upstream::pool::relay_cancellation::CANCELLATION_DELIVERY_TIMEOUT, handle.cancel(Some("the upstream cancelled its request".to_string()))).await);
            return Err(McpError::internal_error(format!("`{method}` was cancelled by the upstream"), None));
        }
        () = tokio::time::sleep(timeout) => {
            drop(tokio::time::timeout(crate::upstream::pool::relay_cancellation::CANCELLATION_DELIVERY_TIMEOUT, handle.cancel(Some("request timed out".to_string()))).await);
            return Err(McpError::internal_error(
                format!("the client did not answer `{method}` within {} ms", timeout.as_millis()),
                None,
            ));
        }
        response = &mut handle.rx => response,
    };
    let result = match response {
        Ok(Ok(result)) => result,
        Ok(Err(ServiceError::McpError(error))) => return Err(error),
        Ok(Err(error)) => {
            return Err(McpError::internal_error(
                format!("the client did not answer `{method}`: {error}"),
                None,
            ));
        }
        Err(_) => {
            return Err(McpError::internal_error(
                format!("the client session closed before answering `{method}`"),
                None,
            ));
        }
    };
    let value = match result {
        ClientResult::ElicitResult(result) => serde_json::to_value(result),
        ClientResult::CreateMessageResult(result) => serde_json::to_value(result),
        ClientResult::ListRootsResult(result) => serde_json::to_value(result),
        _ => {
            return Err(McpError::internal_error(
                format!("the client answered `{method}` with an unexpected result"),
                None,
            ));
        }
    };
    value.map_err(|error| McpError::internal_error(error.to_string(), None))
}

/// Hand one request to the single relayed call on this connection that can
/// return it to an MRTR client, and wait for the client's answer.
pub(in crate::upstream::pool) async fn bridge_to_mrtr(
    routes: &RelayRouteState,
    request: InputRequest,
    upstream_cancel: &CancellationToken,
) -> InputAnswer {
    let method = method_of(&request);
    let sender = {
        let bridges = routes
            .input_bridges
            .lock()
            .map_err(|_| McpError::internal_error("relay input bridge lock poisoned", None))?;
        match bridges.open.len() {
            0 => None,
            1 => bridges.open.values().next().cloned(),
            count => {
                return Err(McpError::internal_error(
                    format!(
                        "Labby cannot tell which of {count} relayed requests on this connection `{method}` belongs to"
                    ),
                    None,
                ));
            }
        }
    };
    let Some(sender) = sender else {
        return Err(McpError::internal_error(
            format!("Labby has no relayed request on this connection to attach `{method}` to"),
            None,
        ));
    };
    let (responder, answer) = oneshot::channel();
    if sender
        .send(UpstreamInputAsk { request, responder })
        .await
        .is_err()
    {
        return Err(McpError::internal_error(
            format!("the relayed request ended before `{method}` could reach the client"),
            None,
        ));
    }
    tokio::select! {
        () = upstream_cancel.cancelled() => Err(McpError::internal_error(
            format!("`{method}` was cancelled by the upstream"),
            None,
        )),
        answer = answer => answer.unwrap_or_else(|_| Err(McpError::internal_error(
            format!("the client did not answer `{method}` before the request ended"),
            None,
        ))),
    }
}
