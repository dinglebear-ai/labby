//! Driving, parking, resuming and abandoning a bridged relay call.

use std::sync::Arc;

use rmcp::RoleServer;
use rmcp::model::{
    ErrorData as McpError, InputRequests, InputRequiredResult, InputResponses, ProgressToken,
    RequestId, ServerResult,
};
use rmcp::service::{Peer, ServiceError};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::super::relay::RelayClientHandler;
use super::super::relay_cache::RelayCacheKey;
use super::super::{CapabilityCallError, UpstreamPool};
use super::answer::validate_answer;
use super::*;

impl UpstreamPool {
    /// Drive a bridged call until it finishes, is parked for a client's
    /// answer, is cancelled through `downstream_cancel`, or reaches `deadline`.
    pub(in crate::upstream::pool) async fn run_bridged_relay_call(
        &self,
        mut call: BridgedCall,
        mut park: RelayInputPark,
        downstream_cancel: &CancellationToken,
        deadline: tokio::time::Instant,
    ) -> Result<BridgedOutcome, CapabilityCallError> {
        if downstream_cancel.is_cancelled() {
            // Preserve early-cancel non-dispatch: the request sees a cancelled
            // token before it can send anything.
            call.cancel.cancel();
        }
        loop {
            let event = tokio::select! {
                biased;
                () = downstream_cancel.cancelled(), if !call.cancel.is_cancelled() => NextEvent::Cancelled,
                result = call.state.result() => NextEvent::Done(result),
                ask = call.asks.recv() => NextEvent::Ask(ask),
                () = tokio::time::sleep_until(deadline) => NextEvent::TimedOut,
            };
            let event = match event {
                NextEvent::Ask(None) => NextEvent::Done(call.state.result().await),
                other => other,
            };
            match event {
                NextEvent::Done(response) => {
                    let finished_task = matches!(&response, Ok(ServerResult::CreateTaskResult(_)));
                    let relay_key = park.relay_key.clone();
                    drop(park.permit.take());
                    let active_calls = park.active_calls.take();
                    if park.parked && !finished_task {
                        self.release_parked_relay(&relay_key, active_calls).await;
                    }
                    return Ok(BridgedOutcome {
                        response,
                        relay_key,
                    });
                }
                NextEvent::Ask(None) => unreachable!("mapped to Done above"),
                NextEvent::Ask(Some(first)) => {
                    let mut asks = vec![first];
                    while let Ok(more) = call.asks.try_recv() {
                        asks.push(more);
                    }
                    if park.rounds >= rmcp::model::DEFAULT_MRTR_MAX_ROUNDS {
                        let message = format!(
                            "upstream `{}` kept asking for client input past {} rounds; Labby cancelled the call",
                            park.binding.upstream,
                            rmcp::model::DEFAULT_MRTR_MAX_ROUNDS
                        );
                        drop(asks);
                        self.abandon_bridged_call(call, park).await;
                        return Err(CapabilityCallError::InputRequiredRoundsExceeded { message });
                    }
                    if self.relay_inputs.is_full() {
                        for ask in asks {
                            drop(ask.responder.send(Err(McpError::internal_error(
                                "Labby is already holding the maximum number of requests waiting for client input",
                                None,
                            ))));
                        }
                        continue;
                    }
                    let result = self.park_bridged_call(call, park, asks).await;
                    return Ok(result);
                }
                NextEvent::Cancelled => {
                    let relay_key = park.relay_key.clone();
                    self.abandon_bridged_call(call, park).await;
                    return Ok(BridgedOutcome {
                        response: Err(ServiceError::Cancelled {
                            reason: Some("downstream request cancelled".to_string()),
                        }),
                        relay_key,
                    });
                }
                NextEvent::TimedOut => {
                    let relay_key = park.relay_key.clone();
                    let timeout = park.timeout;
                    self.abandon_bridged_call(call, park).await;
                    return Ok(BridgedOutcome {
                        response: Err(ServiceError::Timeout { timeout }),
                        relay_key,
                    });
                }
            }
        }
    }

    async fn park_bridged_call(
        &self,
        mut call: BridgedCall,
        mut park: RelayInputPark,
        asks: Vec<UpstreamInputAsk>,
    ) -> BridgedOutcome {
        call.state.detach();
        if !park.parked {
            park.parked = true;
            if let Some((parked_key, handler)) = self.park_relay_connection(&park.relay_key).await {
                park.relay_key = parked_key;
                park.handler = Some(handler);
            }
        }
        park.rounds += 1;
        let round = park.rounds;
        let mut requests = InputRequests::new();
        let mut outstanding = Vec::with_capacity(asks.len());
        for (index, ask) in asks.into_iter().enumerate() {
            let key = format!("labby-{round}-{index}");
            requests.insert(key.clone(), ask.request.clone());
            outstanding.push(OutstandingAsk {
                key,
                request: ask.request,
                responder: ask.responder,
            });
        }
        let relay_key = park.relay_key.clone();
        let timeout = park.timeout;
        tracing::info!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "relay.input.park",
            upstream = %park.binding.upstream,
            kind = park.binding.kind,
            round,
            input_request_count = requests.len(),
            "parked a relayed legacy-upstream call for MRTR client input"
        );
        let token = mint_token();
        self.relay_inputs.put(
            token.clone(),
            ParkedRelayInput {
                park,
                call,
                outstanding,
            },
        );
        let pool = self.clone();
        let expiring = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            if let Some(entry) = pool.relay_inputs.take(&expiring) {
                tracing::info!(
                    surface = "dispatch",
                    service = "upstream.pool",
                    action = "relay.input.expire",
                    upstream = %entry.park.binding.upstream,
                    "client did not retry a parked relay call in time; cancelling the upstream call"
                );
                pool.abandon_bridged_call(entry.call, entry.park).await;
            }
        });
        BridgedOutcome {
            response: Ok(ServerResult::InputRequiredResult(InputRequiredResult::new(
                Some(requests),
                Some(token),
            ))),
            relay_key,
        }
    }

    /// Continue a parked call with the client's `inputResponses`.
    pub(in crate::upstream::pool) async fn resume_relay_input(
        &self,
        token: &str,
        binding: &RelayInputBinding,
        responses: Option<InputResponses>,
        downstream: Peer<RoleServer>,
        downstream_request_id: RequestId,
        progress_token: Option<ProgressToken>,
        downstream_cancel: &CancellationToken,
    ) -> Result<BridgedOutcome, CapabilityCallError> {
        let responses = responses.unwrap_or_default();
        // Checked in place: a refused retry leaves the entry parked, where
        // its expiry can still find it.
        let checked = self.relay_inputs.take_if(token, |entry| {
            if entry.park.binding != *binding {
                return Err(unknown_state_error());
            }
            let mut problems = Vec::new();
            for ask in &entry.outstanding {
                match responses.get(&ask.key) {
                    None => problems.push(format!("`{}` has no inputResponses entry", ask.key)),
                    Some(value) => {
                        if let Err(error) = validate_answer(&ask.request, value) {
                            problems.push(format!("`{}`: {error}", ask.key));
                        }
                    }
                }
            }
            if problems.is_empty() {
                Ok(())
            } else {
                Err(relay_input_error(
                    format!(
                        "inputResponses do not answer the pending requests: {}",
                        problems.join("; ")
                    ),
                    "relay_input_responses_invalid",
                ))
            }
        });
        let mut entry = match checked {
            None => return Err(unknown_state_error()),
            Some(Err(error)) => return Err(error),
            Some(Ok(entry)) => entry,
        };
        if let Some(handler) = &entry.park.handler {
            handler
                .retarget_downstream(downstream, downstream_request_id, progress_token)
                .await;
        }
        for ask in std::mem::take(&mut entry.outstanding) {
            let value = responses.get(&ask.key).cloned().unwrap_or(Value::Null);
            // The upstream may have stopped waiting for this answer; that is
            // its choice, and the call's own result says what happened next.
            drop(ask.responder.send(Ok(value)));
        }
        let deadline = tokio::time::Instant::now() + entry.park.timeout;
        self.run_bridged_relay_call(entry.call, entry.park, downstream_cancel, deadline)
            .await
    }

    /// Drop a parked call whose retry was cancelled before it started.
    pub(in crate::upstream::pool) async fn cancel_relay_input(
        &self,
        token: &str,
        binding: &RelayInputBinding,
    ) {
        let Some(Ok(entry)) = self.relay_inputs.take_if(token, |entry| {
            (entry.park.binding == *binding).then_some(()).ok_or(())
        }) else {
            return;
        };
        self.abandon_bridged_call(entry.call, entry.park).await;
    }

    /// Cancel a bridged call, drop its pending answers and release its parked
    /// relay connection once the cancellation has been dispatched.
    async fn abandon_bridged_call(&self, mut call: BridgedCall, mut park: RelayInputPark) {
        call.cancel.cancel();
        let parked = park.parked;
        let relay_key = park.relay_key.clone();
        let active_calls = park.active_calls.take();
        drop(park);
        match call.state {
            CallState::Local(_) | CallState::Moving | CallState::Done => {
                drop(tokio::time::timeout(ABANDON_GRACE, call.state.result()).await);
                drop(call);
                drop(active_calls);
            }
            CallState::Spawned(_) => {
                let pool = self.clone();
                tokio::spawn(async move {
                    let mut call = call;
                    drop(tokio::time::timeout(ABANDON_GRACE, call.state.result()).await);
                    drop(call);
                    if parked {
                        pool.release_parked_relay(&relay_key, active_calls).await;
                    }
                });
            }
        }
    }

    /// Move a relay connection to a private parked key so the request that
    /// parked it can finish without closing it.
    async fn park_relay_connection(
        &self,
        key: &RelayCacheKey,
    ) -> Option<(RelayCacheKey, RelayClientHandler)> {
        let parked_key = (
            key.0.clone(),
            PARKED_RELAY_SESSION,
            key.2.clone(),
            format!("{}#relay-input-{}", key.3, uuid::Uuid::new_v4().simple()),
        );
        let mut cache = self.relay_connections.write().await;
        let entry = cache.remove(key)?;
        let handler = entry._connection.handler().clone();
        cache.insert(parked_key.clone(), entry);
        Some((parked_key, handler))
    }

    /// Shut a parked relay connection down once no call uses it any more.
    async fn release_parked_relay(&self, key: &RelayCacheKey, active_calls: Option<Arc<()>>) {
        drop(active_calls);
        if key.1 != PARKED_RELAY_SESSION {
            return;
        }
        let removed = {
            let mut cache = self.relay_connections.write().await;
            let idle = cache
                .get(key)
                .is_some_and(|entry| Arc::strong_count(&entry.active_calls) == 1);
            if idle { cache.remove(key) } else { None }
        };
        if let Some(entry) = removed {
            entry.routes.cancellation_writes.close();
            entry.routes.cancellation_writes.wait().await;
            entry
                ._connection
                .shutdown(&key.0, "relay.input.finished")
                .await;
        }
    }

    /// Parked relay calls waiting for a client's retry (tests).
    #[cfg(test)]
    pub(in crate::upstream::pool) fn parked_relay_input_count(&self) -> usize {
        self.relay_inputs.len()
    }
}
