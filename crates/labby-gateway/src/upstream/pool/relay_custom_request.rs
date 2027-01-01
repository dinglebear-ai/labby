//! Generic extension requests (methods Labby does not own) over the relay and
//! pooled connections.
//!
//! The relay path is the default: the request runs on the downstream session's
//! request-scoped relay connection, so the upstream sees the client's current
//! capabilities (extensions included), and the request's progress, cancellation
//! and extension notifications reach the client. The pooled path serves
//! upstreams configured with `MCP_UPSTREAM_RELAY_MODE=pooled`: the request goes
//! out on the shared connection with the client's capabilities in `_meta`.

use std::time::{Duration, Instant};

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
    service_error_affects_connection_health, timed_capability_call_with_timeout,
    upstream_error_passthrough,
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
    /// relay connection, signed in as `subject` when the upstream needs that.
    /// `None` when no connection could be established.
    #[allow(clippy::too_many_arguments)]
    pub async fn custom_request_relayed(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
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
            subject.map(str::to_owned),
            capability_fingerprint(&capabilities),
        );
        let event = UpstreamRequestLog::extension(&config.name, &method, subject.is_some())
            .with_transport(upstream_transport(config));
        log_upstream_request_start(event);
        let downstream_for_request = downstream.clone();
        let hold_epoch = self.rate_limit_holds.epoch(&config.name);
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
                config, subject, downstream, session_id, capabilities
            ) => connection,
        };
        let (peer, routes, cancellation_sender, _generation, _active_call) = match connection {
            Ok(connection) => connection,
            Err(rate_limited) => {
                log_upstream_request_error(
                    event,
                    started.elapsed().as_millis(),
                    "connect_error",
                    None,
                    None,
                    None,
                );
                return rate_limited.map(Err);
            }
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
                self.hold_after_service_error(&config.name, subject, &error, &message, hold_epoch);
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
        request: CustomRequest,
        capabilities: ClientCapabilities,
        cancel: &CancellationToken,
    ) -> Option<Result<CustomResult, CapabilityCallError>> {
        self.custom_request_pooled_within(
            upstream_name,
            request,
            capabilities,
            cancel,
            self.request_timeout,
        )
        .await
    }

    /// [`Self::custom_request_pooled`] with a deadline of its own.
    pub(crate) async fn custom_request_pooled_within(
        &self,
        upstream_name: &str,
        request: CustomRequest,
        capabilities: ClientCapabilities,
        cancel: &CancellationToken,
        timeout: Duration,
    ) -> Option<Result<CustomResult, CapabilityCallError>> {
        let peer = match self
            .acquire_request_peer(
                upstream_name,
                UpstreamCapability::Tools,
                "extension.request",
            )
            .await?
        {
            Ok(peer) => peer,
            Err(error) => return Some(Err(error)),
        };
        Some(
            self.custom_request_on(
                upstream_name,
                None,
                peer,
                request,
                capabilities,
                cancel,
                timeout,
            )
            .await,
        )
    }

    /// [`Self::custom_request_pooled`] for an upstream that `subject` signs in
    /// to: the request goes out on that person's own connection.
    pub async fn subject_scoped_custom_request(
        &self,
        config: &UpstreamConfig,
        subject: &str,
        request: CustomRequest,
        capabilities: ClientCapabilities,
        cancel: &CancellationToken,
    ) -> Result<CustomResult, CapabilityCallError> {
        let peer = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(CapabilityCallError::Cancelled {
                    message: downstream_cancelled("downstream request cancelled while connecting"),
                });
            }
            peer = self.acquire_subject_peer(config, subject) => peer,
        };
        // The reason can name an address that the caller may not know.
        let peer = peer.map_err(|error| {
            self.rate_limited_connect_error(config, subject, &error.to_string())
                .unwrap_or_else(|| CapabilityCallError::Transport {
                    message: format!("failed to connect upstream `{}`", config.name),
                })
        })?;
        self.custom_request_on(
            &config.name,
            Some(subject),
            peer,
            request,
            capabilities,
            cancel,
            self.request_timeout,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn custom_request_on(
        &self,
        upstream_name: &str,
        subject: Option<&str>,
        peer: Peer<rmcp::RoleClient>,
        mut request: CustomRequest,
        capabilities: ClientCapabilities,
        cancel: &CancellationToken,
        timeout: Duration,
    ) -> Result<CustomResult, CapabilityCallError> {
        let started = Instant::now();
        let method = request.method.clone();
        let event = UpstreamRequestLog::extension(upstream_name, &method, subject.is_some());
        log_upstream_request_start(event);
        let mut meta: RequestMetaObject = std::mem::take(request.get_meta_mut());
        // The shared connection mints its own progress token; a downstream one
        // cannot be routed back from here.
        meta.0.0.remove("progressToken");
        meta.set_client_capabilities(pooled_client_capabilities(capabilities));
        let options = PeerRequestOptions::no_options().with_meta(meta);
        // Dropping the wait (caller cancelled, deadline) tells the upstream
        // to stop, with the same bounded delivery as pooled tool calls.
        let rpc = async {
            let handle = peer
                .send_cancellable_request(ClientRequest::CustomRequest(request), options)
                .await?;
            let mut guard =
                CancelUpstreamOnDrop::armed(handle.peer.clone(), upstream_name, handle.id.clone());
            let response = handle.await_response().await;
            guard.disarm();
            as_custom_result(response?).ok_or(ServiceError::UnexpectedResponse)
        };
        // Extension calls share the upstream's bulkhead, deadline, size cap,
        // 429 hold and breaker rules with tool calls.
        timed_capability_call_with_timeout(
            self,
            timeout,
            upstream_name,
            UpstreamCapability::Tools,
            event,
            started,
            rpc,
            custom_result_size,
            subject,
            |error| {
                format!(
                    "upstream `{method}` failed: {}",
                    bounded_service_error_text(error)
                )
            },
            format!(
                "upstream `{method}` timed out after {}ms",
                timeout.as_millis()
            ),
            Some(cancel),
        )
        .await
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rmcp::model::{CustomRequest, CustomResult, ErrorData};
    use rmcp::service::RequestContext;
    use rmcp::{RoleServer, ServerHandler};
    use tokio_util::sync::CancellationToken;

    use super::super::super::CapabilityCallError;
    use super::super::super::testsupport::catalog_pool_with_server_and_timeout;

    #[derive(Clone)]
    struct SlowExtension;

    impl ServerHandler for SlowExtension {
        async fn on_custom_request(
            &self,
            _request: CustomRequest,
            _context: RequestContext<RoleServer>,
        ) -> Result<CustomResult, ErrorData> {
            std::future::pending().await
        }
    }

    /// Waiting for the bulkhead spends the same request timeout as the
    /// response: a queued extension request never gets a second full timeout.
    /// Real time: the capability-call budget is measured on `std` time.
    #[tokio::test]
    async fn a_queued_pooled_extension_request_has_one_deadline() {
        let timeout = Duration::from_secs(4);
        let pool = catalog_pool_with_server_and_timeout("ext", SlowExtension, Some(timeout)).await;
        let mut held = Vec::new();
        for _ in 0..pool.call_concurrency {
            held.push(pool.acquire_upstream_call_permit("ext").await.unwrap());
        }
        let release = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(held);
        });
        let started = std::time::Instant::now();
        let outcome = pool
            .custom_request_pooled(
                "ext",
                CustomRequest::new("x.example/slow", None),
                rmcp::model::ClientCapabilities::default(),
                &CancellationToken::new(),
            )
            .await
            .expect("connected");
        assert!(
            matches!(outcome, Err(CapabilityCallError::Timeout { .. })),
            "{outcome:?}"
        );
        // Two budgets would end at about 6 s.
        assert!(
            started.elapsed() < timeout + Duration::from_millis(1500),
            "{:?}",
            started.elapsed()
        );
        release.await.unwrap();
    }
}
