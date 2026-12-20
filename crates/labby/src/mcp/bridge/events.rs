//! MCP Events (SEP-3415) through the stdio bridge.
//!
//! `events/list` and `events/poll` are plain request/response calls and are
//! forwarded like any other custom request. `events/stream` is relayed: the
//! daemon pushes `notifications/events/*` on the bridge's outbound request,
//! tagged with that request's id, and the bridge re-tags each one with the
//! downstream request id before passing it on. Webhook delivery needs a
//! caller the daemon can verify over HTTP, so `events/subscribe` and
//! `events/unsubscribe` are refused here and `webhook` is removed from the
//! delivery modes the bridge reports.

use std::time::Duration;

use rmcp::{
    ErrorData, RoleServer,
    model::{
        ClientRequest, CustomNotification, CustomRequest, CustomResult, ErrorCode, GetMeta as _,
        RequestId, ServerNotification, ServerResult,
    },
    service::{PeerRequestOptions, RequestContext},
};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use super::{BridgeServerHandler, bridge_error, unexpected_response};

const SUBSCRIPTION_ID: &str = "io.modelcontextprotocol/subscriptionId";
const NOTIFICATION_PREFIX: &str = "notifications/events/";
const TERMINATED: &str = "notifications/events/terminated";
const UNSUPPORTED: i32 = -32026;
const INTERNAL_ERROR: i32 = -32603;
/// Notifications reach the client handler on their own task, so a final
/// result can overtake the last few, including the `terminated` the daemon
/// sends before it ends a stream. After the result, forward until this
/// stream's `terminated` has passed, waiting at most this long for it.
const DRAIN_WINDOW: Duration = Duration::from_secs(1);

/// Whether a daemon-to-bridge notification belongs to an event stream.
pub(super) fn is_event_notification(notification: &CustomNotification) -> bool {
    notification.method.starts_with(NOTIFICATION_PREFIX)
}

impl BridgeServerHandler {
    pub(super) async fn handle_event_request(
        &self,
        request: CustomRequest,
        context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        match request.method.as_str() {
            "events/subscribe" | "events/unsubscribe" => Err(ErrorData::new(
                ErrorCode(UNSUPPORTED),
                "Webhook delivery needs a direct HTTP connection to Labby",
                Some(json!({"feature": "deliveryMode", "value": "webhook"})),
            )),
            "events/stream" => self.relay_stream(request, &context).await,
            "events/list" => {
                let mut result = self.forward_custom(request, &context).await?;
                drop_webhook(&mut result.0);
                Ok(result)
            }
            _ => self.forward_custom(request, &context).await,
        }
    }

    async fn forward_custom(
        &self,
        request: CustomRequest,
        context: &RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        let action = request.method.clone();
        let result = self
            .forward_request(ClientRequest::CustomRequest(request), context, &action)
            .await?;
        as_custom(result).ok_or_else(|| unexpected_response(&action))
    }

    async fn relay_stream(
        &self,
        request: CustomRequest,
        context: &RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        const ACTION: &str = "events/stream";
        let mut meta = context.meta.clone();
        if let Some(client_info) = context.client_info() {
            meta.set_client_info(client_info);
        }
        // Subscribe before sending so the daemon's first notification
        // cannot arrive ahead of the receiver.
        let mut events = self.client.events.subscribe();
        let mut handle = self
            .peer
            .send_cancellable_request(
                ClientRequest::CustomRequest(request),
                PeerRequestOptions::no_options().with_meta(meta),
            )
            .await
            .map_err(|error| bridge_error(ACTION, error))?;
        let upstream = handle.id.clone();
        // A dropped await must still end the daemon's stream and free its slot.
        let mut abandon_guard = labby_gateway::upstream::pool::CancelUpstreamOnDrop::armed(
            handle.peer.clone(),
            "labby-daemon",
            upstream.clone(),
        );
        let downstream = context.id.clone();
        let relay = Relay {
            context,
            upstream: &upstream,
            downstream: &downstream,
        };
        let mut terminated = false;

        loop {
            tokio::select! {
                biased;
                () = context.ct.cancelled() => {
                    abandon_guard.disarm();
                    drop(handle.cancel(Some("downstream stream cancelled".to_owned())).await);
                    return Ok(complete(&downstream));
                }
                event = events.recv() => match event {
                    Ok(notification) => {
                        terminated |= relay.ends_stream(&notification);
                        // Delivery can block on a backpressured client;
                        // cancellation must still end the stream.
                        let forwarded = tokio::select! {
                            biased;
                            () = context.ct.cancelled() => None,
                            forwarded = relay.forward(notification) => Some(forwarded),
                        };
                        let Some(forwarded) = forwarded else {
                            abandon_guard.disarm();
                            drop(handle.cancel(Some("downstream stream cancelled".to_owned())).await);
                            return Ok(complete(&downstream));
                        };
                        if !forwarded {
                            abandon_guard.disarm();
                            drop(handle.cancel(Some("downstream client went away".to_owned())).await);
                            return Ok(complete(&downstream));
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::warn!(
                            surface = "mcp",
                            service = "labby",
                            action = "bridge.events_stream",
                            subsystem = "mcp_bridge",
                            skipped,
                            "event relay fell behind; ending the stream so the client resumes from its cursor"
                        );
                        relay.terminate_lagged().await;
                        abandon_guard.disarm();
                        drop(handle.cancel(Some("bridge event relay fell behind".to_owned())).await);
                        return Ok(complete(&downstream));
                    }
                    Err(RecvError::Closed) => {
                        abandon_guard.disarm();
                        drop(handle.cancel(Some("bridge event relay closed".to_owned())).await);
                        return Ok(complete(&downstream));
                    }
                },
                response = &mut handle.rx => {
                    abandon_guard.disarm();
                    let response = response
                        .map_err(|_| bridge_error(ACTION, rmcp::service::ServiceError::TransportClosed))?
                        .map_err(|error| bridge_error(ACTION, error));
                    // One absolute window, so a busy bus cannot keep a
                    // finished stream open; cancellation still ends it. An
                    // error answer opened no stream, so it has nothing to drain.
                    let drain_until = tokio::time::Instant::now() + DRAIN_WINDOW;
                    while !terminated && response.is_ok() {
                        let notification = tokio::select! {
                            biased;
                            () = context.ct.cancelled() => break,
                            next = tokio::time::timeout_at(drain_until, events.recv()) => match next {
                                Ok(Ok(notification)) => notification,
                                _ => break,
                            },
                        };
                        terminated = relay.ends_stream(&notification);
                        let forwarded = tokio::select! {
                            biased;
                            () = context.ct.cancelled() => false,
                            forwarded = relay.forward(notification) => forwarded,
                        };
                        if !forwarded {
                            break;
                        }
                    }
                    let mut result = as_custom(response?).ok_or_else(|| unexpected_response(ACTION))?;
                    retag_result(&mut result.0, &downstream);
                    return Ok(result);
                }
            }
        }
    }
}

struct Relay<'a> {
    context: &'a RequestContext<RoleServer>,
    upstream: &'a RequestId,
    downstream: &'a RequestId,
}

impl Relay<'_> {
    /// Whether `notification` is this stream's `terminated`.
    fn ends_stream(&self, notification: &CustomNotification) -> bool {
        notification.method == TERMINATED
            && notification.get_meta().subscription_id().as_ref() == Some(self.upstream)
    }

    /// Forward one notification if it belongs to this stream. Returns false
    /// only when the downstream client can no longer be reached.
    async fn forward(&self, mut notification: CustomNotification) -> bool {
        if notification.get_meta().subscription_id().as_ref() != Some(self.upstream) {
            return true;
        }
        notification
            .get_meta_mut()
            .set_subscription_id(self.downstream.clone());
        self.context
            .peer
            .send_notification(ServerNotification::CustomNotification(notification))
            .await
            .is_ok()
    }

    async fn terminate_lagged(&self) {
        let mut notification = CustomNotification::new(
            TERMINATED,
            Some(json!({"error": {
                "code": INTERNAL_ERROR,
                "message": "The Labby bridge fell behind this stream; resume from the last cursor.",
                "data": {"kind": "unavailable", "reason": "bridge_lagged"},
            }})),
        );
        notification
            .get_meta_mut()
            .set_subscription_id(self.downstream.clone());
        drop(
            self.context
                .peer
                .send_notification(ServerNotification::CustomNotification(notification))
                .await,
        );
    }
}

/// rmcp decodes results into an untagged union, so an events result can come
/// back as another variant: the stream's final `{"resultType":"complete"}`
/// decodes as a task acknowledgement. Read any of them back as JSON.
fn as_custom(result: ServerResult) -> Option<CustomResult> {
    match result {
        ServerResult::CustomResult(result) => Some(result),
        other => serde_json::to_value(other).ok().map(CustomResult),
    }
}

fn complete(subscription: &RequestId) -> CustomResult {
    CustomResult(json!({
        "resultType": "complete",
        "_meta": {SUBSCRIPTION_ID: subscription.clone().into_json_value()},
    }))
}

fn retag_result(result: &mut Value, subscription: &RequestId) {
    if let Value::Object(result) = result {
        let meta = result
            .entry("_meta")
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Value::Object(meta) = meta {
            meta.insert(
                SUBSCRIPTION_ID.to_owned(),
                subscription.clone().into_json_value(),
            );
        }
    }
}

/// Remove `webhook` from every advertised event's delivery modes.
fn drop_webhook(result: &mut Value) {
    let Some(events) = result.get_mut("events").and_then(Value::as_array_mut) else {
        return;
    };
    for event in events {
        if let Some(modes) = event.get_mut("delivery").and_then(Value::as_array_mut) {
            modes.retain(|mode| mode.as_str() != Some("webhook"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_drops_webhook_delivery() {
        let mut result = json!({"resultType":"complete","events":[
            {"name":"a","delivery":["push","poll","webhook"]},
            {"name":"b"},
        ]});
        drop_webhook(&mut result);
        assert_eq!(result["events"][0]["delivery"], json!(["push", "poll"]));
        assert!(result["events"][1].get("delivery").is_none());
    }

    #[test]
    fn stream_result_carries_the_downstream_subscription() {
        let mut result = json!({"resultType":"complete","_meta":{SUBSCRIPTION_ID: 9}});
        retag_result(&mut result, &RequestId::Number(3));
        assert_eq!(result["_meta"][SUBSCRIPTION_ID], 3);
        assert_eq!(
            complete(&RequestId::Number(4)).0["_meta"][SUBSCRIPTION_ID],
            4
        );
    }
}
