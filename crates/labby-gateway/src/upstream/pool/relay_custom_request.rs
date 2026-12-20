//! Generic extension requests (methods Labby does not own) over the relay and
//! pooled connections.
//!
//! The relay path is the default: the request runs on the downstream session's
//! request-scoped relay connection, so the upstream sees the client's current
//! capabilities (extensions included), and the request's progress, cancellation
//! and extension notifications reach the client. The pooled path serves
//! upstreams configured with `MCP_UPSTREAM_RELAY_MODE=pooled`: the request goes
//! out on the shared connection with the client's capabilities in `_meta`.

use std::time::Instant;

use rmcp::RoleServer;
use rmcp::model::{
    ClientCapabilities, ClientRequest, CustomRequest, CustomResult, GetMeta as _, RequestId,
    RequestMetaObject, ServerResult,
};
use rmcp::service::{Peer, PeerRequestOptions, ServiceError};
use tokio_util::sync::CancellationToken;

use labby_runtime::gateway_config::UpstreamConfig;

use super::super::super::types::UpstreamCapability;
use super::super::CapabilityCallError;
use super::super::UpstreamPool;
use super::super::capability_call::{
    bound_upstream_service_error, bounded_service_error_text, capability_error_with_passthrough,
    service_error_affects_connection_health, upstream_error_passthrough,
};
use super::super::helpers::{max_response_bytes, upstream_transport};
use super::super::logging::{
    UpstreamRequestLog, log_upstream_request_cancelled, log_upstream_request_error,
    log_upstream_request_finish, log_upstream_request_start,
};
use super::super::relay_cache::capability_fingerprint;
use super::super::relay_cancellation::{RelayPermitOutcome, await_relay_permit};
use super::super::tool_call_cancel::CancelUpstreamOnDrop;
use super::{downstream_cancelled, send_relay_request};

/// Client capabilities the pooled path forwards for one request: the caller's
/// extension (Tasks withheld) and `experimental` keys, projected and bounded
/// like the relay's.
///
/// The shared connection has no handler for server-to-client requests and
/// cannot route a task created for this caller back to it, so input kinds and
/// the Tasks extension stay off this path; callers that broker input add the
/// modes they can deliver themselves.
pub fn pooled_client_capabilities(capabilities: ClientCapabilities) -> ClientCapabilities {
    let projected = super::super::relay_client_capabilities(capabilities);
    let mut capabilities = ClientCapabilities::default();
    capabilities.experimental = projected.experimental;
    capabilities.extensions = projected.extensions.and_then(|mut extensions| {
        extensions.remove(rmcp::model::TASKS_EXTENSION_ID);
        (!extensions.is_empty()).then_some(extensions)
    });
    capabilities
}

fn custom_result_size(result: &CustomResult) -> usize {
    serde_json::to_vec(&result.0).map_or(usize::MAX, |bytes| bytes.len())
}

fn too_large(size: usize) -> Option<CapabilityCallError> {
    let max = max_response_bytes();
    (size > max).then(|| CapabilityCallError::ResponseTooLarge {
        message: format!("upstream response too large ({size} bytes, max {max})"),
    })
}

fn failure(error: ServiceError, message: String) -> CapabilityCallError {
    capability_error_with_passthrough(
        upstream_error_passthrough(&error),
        bound_upstream_service_error(error),
        message,
    )
}

impl UpstreamPool {
    /// Send an extension request to `config`'s upstream over a request-scoped
    /// relay connection. `None` when no connection could be established.
    #[allow(clippy::too_many_arguments)]
    pub async fn custom_request_relayed(
        &self,
        config: &UpstreamConfig,
        mut request: CustomRequest,
        downstream: Peer<RoleServer>,
        downstream_request_id: RequestId,
        downstream_cancel: CancellationToken,
        session_id: u64,
        capabilities: ClientCapabilities,
    ) -> Option<Result<CustomResult, CapabilityCallError>> {
        let mut capabilities = super::super::relay_client_capabilities(capabilities);
        // Extension requests do not run as resumable bridged calls, so an
        // MRTR client cannot answer an upstream's input request here. Only a
        // legacy session, which answers in flight, keeps its input modes.
        if super::super::relay_input::legacy_session_capabilities(&downstream).is_none() {
            capabilities.elicitation = None;
            capabilities.sampling = None;
            capabilities.roots = None;
        }
        let capabilities =
            super::super::relay_input::servable_input_capabilities(capabilities, &downstream);
        let started = Instant::now();
        let method = request.method.clone();
        if downstream_cancel.is_cancelled() {
            return Some(Err(CapabilityCallError::Cancelled {
                message: downstream_cancelled("downstream request was already cancelled"),
            }));
        }
        let mut request_meta = std::mem::take(request.get_meta_mut());
        request_meta.set_client_capabilities(capabilities.clone());
        let timeout = self.relay_timeout;
        let deadline = tokio::time::Instant::now() + timeout;
        let relay_key = (
            config.name.clone(),
            session_id,
            None,
            capability_fingerprint(&capabilities),
        );
        let event = UpstreamRequestLog::extension(&config.name, &method, false)
            .with_transport(upstream_transport(config));
        log_upstream_request_start(event);
        let downstream_for_request = downstream.clone();
        let connection = tokio::select! {
            biased;
            () = downstream_cancel.cancelled() => {
                log_upstream_request_cancelled(event, started.elapsed().as_millis(), "connect_cancelled");
                return Some(Err(CapabilityCallError::Cancelled {
                    message: downstream_cancelled("downstream request cancelled while connecting"),
                }));
            }
            () = tokio::time::sleep_until(deadline) => {
                log_upstream_request_error(event, started.elapsed().as_millis(), "connect_timeout", None, None, None);
                return Some(Err(CapabilityCallError::Timeout {
                    message: format!("upstream `{}` relay connection timed out", config.name),
                }));
            }
            connection = self.acquire_or_connect_relay(
                config, None, downstream, session_id, capabilities
            ) => connection,
        };
        let Some((peer, routes, cancellation_sender, _generation, _active_call)) = connection
        else {
            log_upstream_request_error(
                event,
                started.elapsed().as_millis(),
                "connect_error",
                None,
                None,
                None,
            );
            return self.held_relay_error(&config.name, None).map(Err);
        };
        let _permit = match await_relay_permit(
            self.acquire_upstream_call_permit(&config.name),
            &downstream_cancel,
            deadline,
        )
        .await
        {
            RelayPermitOutcome::Acquired(Ok(permit)) => permit,
            RelayPermitOutcome::Acquired(Err(message)) => {
                return Some(Err(CapabilityCallError::Other { message }));
            }
            RelayPermitOutcome::Cancelled => {
                log_upstream_request_cancelled(event, started.elapsed().as_millis(), "cancelled");
                return Some(Err(CapabilityCallError::Cancelled {
                    message: downstream_cancelled("downstream request cancelled while queued"),
                }));
            }
            RelayPermitOutcome::TimedOut => {
                return Some(Err(CapabilityCallError::QueueSaturated {
                    message: format!(
                        "upstream `{}` relay concurrency queue timed out",
                        config.name
                    ),
                }));
            }
        };
        let response = send_relay_request(
            &peer,
            &routes,
            &downstream_for_request,
            &config.name,
            cancellation_sender.as_ref(),
            ClientRequest::CustomRequest(request),
            Some(request_meta),
            downstream_request_id,
            downstream_cancel,
            timeout,
            deadline,
        )
        .await;
        let elapsed = || started.elapsed().as_millis();
        match response.map(as_custom_result) {
            Ok(Some(result)) => {
                let size = custom_result_size(&result);
                if let Some(error) = too_large(size) {
                    log_upstream_request_error(
                        event,
                        elapsed(),
                        "response_too_large",
                        None,
                        Some(size),
                        Some(max_response_bytes()),
                    );
                    return Some(Err(error));
                }
                log_upstream_request_finish(event, elapsed(), Some(size));
                Some(Ok(result))
            }
            Ok(None) => {
                self.evict_relay_connection(&relay_key).await;
                log_upstream_request_error(event, elapsed(), "protocol_error", None, None, None);
                Some(Err(CapabilityCallError::Protocol {
                    message: format!(
                        "upstream `{}` answered `{method}` with an unexpected result",
                        config.name
                    ),
                }))
            }
            Err(error @ ServiceError::Cancelled { .. }) => {
                log_upstream_request_cancelled(event, elapsed(), "cancelled");
                Some(Err(CapabilityCallError::Cancelled {
                    message: error.to_string(),
                }))
            }
            Err(error) => {
                if service_error_affects_connection_health(&error) {
                    self.evict_relay_connection(&relay_key).await;
                }
                log_upstream_request_error(
                    event,
                    elapsed(),
                    "upstream_error",
                    Some(&error),
                    None,
                    None,
                );
                let message = format!(
                    "relayed upstream `{method}` failed: {}",
                    bounded_service_error_text(&error)
                );
                Some(Err(failure(error, message)))
            }
        }
    }

    /// Send an extension request on the shared pooled connection, carrying the
    /// client's capabilities (Tasks withheld) in `_meta`. `None` when the
    /// upstream is not connected.
    pub async fn custom_request_pooled(
        &self,
        upstream_name: &str,
        mut request: CustomRequest,
        capabilities: ClientCapabilities,
        cancel: &CancellationToken,
    ) -> Option<Result<CustomResult, CapabilityCallError>> {
        let started = Instant::now();
        let method = request.method.clone();
        let event = UpstreamRequestLog::extension(upstream_name, &method, false);
        let peer = self
            .acquire_peer(
                upstream_name,
                UpstreamCapability::Tools,
                "extension.request",
            )
            .await?;
        log_upstream_request_start(event);
        // Extension calls share the upstream's bulkhead with tool calls, and
        // hold the permit until the response (or cancellation) completes.
        let permit_wait = tokio::time::timeout(
            self.request_timeout,
            self.acquire_upstream_call_permit(upstream_name),
        );
        let _permit = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                log_upstream_request_cancelled(event, started.elapsed().as_millis(), "cancelled");
                return Some(Err(CapabilityCallError::Cancelled {
                    message: downstream_cancelled("downstream request cancelled while queued"),
                }));
            }
            outcome = permit_wait => match outcome {
                Ok(Ok(permit)) => permit,
                Ok(Err(message)) => {
                    log_upstream_request_error(event, started.elapsed().as_millis(), "queue_saturated", None, None, None);
                    return Some(Err(CapabilityCallError::QueueSaturated { message }));
                }
                Err(_) => {
                    log_upstream_request_error(event, started.elapsed().as_millis(), "queue_saturated", None, None, None);
                    return Some(Err(CapabilityCallError::QueueSaturated {
                        message: format!(
                            "upstream `{upstream_name}` concurrency queue timed out"
                        ),
                    }));
                }
            },
        };
        let mut meta: RequestMetaObject = std::mem::take(request.get_meta_mut());
        // The shared connection mints its own progress token; a downstream one
        // cannot be routed back from here.
        meta.0.0.remove("progressToken");
        meta.set_client_capabilities(pooled_client_capabilities(capabilities));
        let options = PeerRequestOptions::no_options().with_meta(meta);
        let sent = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                log_upstream_request_cancelled(event, started.elapsed().as_millis(), "cancelled");
                return Some(Err(CapabilityCallError::Cancelled {
                    message: downstream_cancelled("downstream request was already cancelled"),
                }));
            }
            sent = peer.send_cancellable_request(ClientRequest::CustomRequest(request), options) => sent,
        };
        let handle = match sent {
            Ok(handle) => handle,
            Err(error) => {
                let message = format!(
                    "upstream `{method}` failed: {}",
                    bounded_service_error_text(&error)
                );
                return Some(Err(failure(error, message)));
            }
        };
        // Dropping the wait (caller cancelled, deadline) tells the upstream
        // to stop, with the same bounded delivery as pooled tool calls.
        let mut guard =
            CancelUpstreamOnDrop::armed(handle.peer.clone(), upstream_name, handle.id.clone());
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                log_upstream_request_cancelled(event, started.elapsed().as_millis(), "cancelled");
                return Some(Err(CapabilityCallError::Cancelled {
                    message: downstream_cancelled("downstream request cancelled"),
                }));
            }
            response = tokio::time::timeout(self.request_timeout, handle.await_response()) => response,
        };
        if response.is_ok() {
            guard.disarm();
        }
        let elapsed = started.elapsed().as_millis();
        match response.map(|result| result.map(as_custom_result)) {
            Err(_) => {
                log_upstream_request_error(event, elapsed, "timeout", None, None, None);
                Some(Err(CapabilityCallError::Timeout {
                    message: format!(
                        "upstream `{method}` timed out after {}ms",
                        self.request_timeout.as_millis()
                    ),
                }))
            }
            Ok(Ok(Some(result))) => {
                let size = custom_result_size(&result);
                if let Some(error) = too_large(size) {
                    log_upstream_request_error(
                        event,
                        elapsed,
                        "response_too_large",
                        None,
                        Some(size),
                        Some(max_response_bytes()),
                    );
                    return Some(Err(error));
                }
                log_upstream_request_finish(event, elapsed, Some(size));
                Some(Ok(result))
            }
            Ok(Ok(None)) => Some(Err(CapabilityCallError::Protocol {
                message: format!(
                    "upstream `{upstream_name}` answered `{method}` with an unexpected result"
                ),
            })),
            Ok(Err(error)) => {
                log_upstream_request_error(
                    event,
                    elapsed,
                    "upstream_error",
                    Some(&error),
                    None,
                    None,
                );
                let message = format!(
                    "upstream `{method}` failed: {}",
                    bounded_service_error_text(&error)
                );
                Some(Err(failure(error, message)))
            }
        }
    }
}

/// rmcp decodes results into an untagged union, so a valid extension result
/// can come back as a built-in variant (`{"resultType":"complete"}` decodes as
/// a task acknowledgement). Read any variant back as the extension's JSON.
fn as_custom_result(result: ServerResult) -> Option<CustomResult> {
    match result {
        ServerResult::CustomResult(result) => Some(result),
        other => serde_json::to_value(other).ok().map(CustomResult),
    }
}
