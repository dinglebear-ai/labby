//! `events/poll` and `events/stream` (push) delivery over the inbox event log.
//!
//! Both are read-only views of the log: they never acknowledge, claim, or
//! change delivery state, so a poller, a push stream, a webhook, and Code Mode
//! can all watch one inbox without stealing events from each other.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::TransactionBehavior;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::super::{
    agent_messages::MessageEnrollment,
    codemode_notices::{NoticeConsumer, NoticeError, NoticeRecipient, now_ms, register_in},
};
use super::replay::{ReplayBatch, ReplayRequest, read};
use super::types::EventError;
use super::{AgentEvents, EventAuthorizer, require_current};

const MAX_STREAMS: usize = 256;
const MAX_STREAMS_PER_RECIPIENT: usize = 8;
const NEXT_POLL_MS: u64 = 10_000;
/// Consecutive failed authority checks before a stream gives up.
const MAX_AUTHORITY_MISSES: u32 = 3;

pub(crate) const ACTIVE: &str = "notifications/events/active";
pub(crate) const EVENT: &str = "notifications/events/event";
pub(crate) const ERROR: &str = "notifications/events/error";
pub(crate) const HEARTBEAT: &str = "notifications/events/heartbeat";
pub(crate) const TERMINATED: &str = "notifications/events/terminated";

/// Where a push stream writes. The adapter adds the subscription id.
pub(crate) trait EventSink: Send + Sync {
    /// Send one `notifications/events/*` notification. `false` means the
    /// client is gone and the stream should end.
    fn send(
        &self,
        method: &'static str,
        params: serde_json::Value,
    ) -> impl Future<Output = bool> + Send;
}

/// Why a push stream ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StreamEnd {
    /// The request was cancelled (client abort or `notifications/cancelled`).
    Cancelled,
    /// A notification could not be written.
    ClientGone,
    /// The server sent `notifications/events/terminated`.
    Terminated,
}

/// Counts open push streams so one caller cannot exhaust the daemon.
#[derive(Default)]
pub(super) struct StreamSlots(std::sync::Mutex<HashMap<String, usize>>);

pub(super) struct StreamSlot<'a> {
    slots: &'a StreamSlots,
    key: String,
}

impl StreamSlots {
    fn acquire(&self, key: &str) -> Result<StreamSlot<'_>, EventError> {
        let mut slots = self.0.lock().map_err(|_| NoticeError::Unavailable)?;
        let total: usize = slots.values().sum();
        let owned = slots.get(key).copied().unwrap_or(0);
        if total >= MAX_STREAMS || owned >= MAX_STREAMS_PER_RECIPIENT {
            return Err(EventError::Exhausted("streams"));
        }
        *slots.entry(key.to_owned()).or_default() += 1;
        Ok(StreamSlot {
            slots: self,
            key: key.to_owned(),
        })
    }
}

impl Drop for StreamSlot<'_> {
    fn drop(&mut self) {
        if let Ok(mut slots) = self.slots.0.lock()
            && let Some(count) = slots.get_mut(&self.key)
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                slots.remove(&self.key);
            }
        }
    }
}

impl AgentEvents {
    /// The inbox a poll or stream reads. Ordinary recipients get (or keep)
    /// their own inbox; a message session reads only its enrolled inbox.
    pub(crate) async fn inbox_for(
        &self,
        recipient: &NoticeRecipient,
        enrollment: Option<&MessageEnrollment>,
        session_messages: bool,
    ) -> Result<String, EventError> {
        let message_inbox = matches!(recipient.consumer, NoticeConsumer::MessageSession { .. });
        match (enrollment, session_messages, message_inbox) {
            (Some(enrollment), true, true) if enrollment.binding.recipient == *recipient => {
                Ok(enrollment.inbox_id.clone())
            }
            (None, false, false) => {
                let key = recipient.key()?;
                let scope = recipient.scope();
                let owner = recipient.conversation_owner();
                // Registration is an idempotent upsert that every poll and
                // stream needs before it can read. Waiting for its commit keeps
                // a slow disk from failing the request with an ambiguous
                // `Deadline`; admission is still bounded, so a held store
                // answers `Busy` as before.
                Ok(self
                    .store
                    .run_event_settled(move |db| {
                        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                        let address = register_in(&tx, &key, scope, owner.as_deref(), now_ms())?;
                        tx.commit()?;
                        Ok(address.id)
                    })
                    .await?)
            }
            _ => Err(NoticeError::Identity.into()),
        }
    }

    async fn read_batch(
        &self,
        inbox: String,
        request: ReplayRequest,
    ) -> Result<ReplayBatch, EventError> {
        self.store
            .run(move |db| Ok(read(db, &inbox, &request, now_ms())))
            .await?
    }

    /// `events/poll`: one bounded batch after the cursor.
    pub(crate) async fn poll(
        &self,
        inbox: String,
        request: ReplayRequest,
    ) -> Result<serde_json::Value, EventError> {
        let batch = self.read_batch(inbox, request).await?;
        Ok(json!({
            "resultType": "complete",
            "events": batch.events,
            "cursor": batch.cursor,
            "truncated": batch.truncated,
            "hasMore": batch.has_more,
            "nextPollMs": if batch.has_more { 0 } else { NEXT_POLL_MS },
        }))
    }

    /// `events/stream`: confirm with `active`, replay the backlog, then push
    /// each new event until cancelled. Heartbeats re-check the caller's
    /// authority and carry the cursor forward through quiet periods.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn stream<S: EventSink>(
        &self,
        owner: &str,
        inbox: String,
        check: Arc<dyn EventAuthorizer>,
        mut request: ReplayRequest,
        heartbeat_ms: u64,
        sink: &S,
        cancel: CancellationToken,
    ) -> Result<StreamEnd, EventError> {
        let _slot = self.streams.acquire(owner)?;
        let signal = self.store.publish_signal();
        let mut notified = Box::pin(Arc::clone(&signal).notified_owned());
        notified.as_mut().enable();
        let first = self.read_batch(inbox.clone(), request.clone()).await?;
        let active = json!({
            "cursor": first.start_cursor(&inbox),
            "truncated": first.truncated,
            "heartbeatMs": heartbeat_ms,
        });
        if !sink.send(ACTIVE, active).await {
            return Ok(StreamEnd::ClientGone);
        }
        // Delivery can block on a backpressured client; cancellation still
        // ends the stream and frees its slot.
        let Some(pushed) =
            until_cancelled(&cancel, self.push(&inbox, &mut request, first, sink)).await
        else {
            return Ok(StreamEnd::Cancelled);
        };
        // Once `active` is sent, a failure is reported on the stream, as the
        // live loop does; the next catch-up resumes from the last page sent.
        match pushed {
            Ok(true) => {}
            Ok(false) => return Ok(StreamEnd::ClientGone),
            Err(error @ EventError::Store(NoticeError::NotFound)) => {
                return self.terminate(sink, error).await;
            }
            Err(error) => {
                let body = json!({"error": error.wire().to_json()});
                if !sink.send(ERROR, body).await {
                    return Ok(StreamEnd::ClientGone);
                }
            }
        }
        // `maxAgeMs` bounds the backlog replayed at open. Everything after
        // it is newer than that floor, so live catch-ups must not recompute
        // the floor against the current time and drop delayed events.
        request.max_age_ms = None;
        let period = Duration::from_millis(heartbeat_ms);
        let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut authority_misses = 0;
        loop {
            // An overdue heartbeat (authority check) wins over publication
            // wakeups, so sustained traffic cannot keep a revoked caller
            // subscribed.
            let delivered = tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok(StreamEnd::Cancelled),
                _ = heartbeat.tick() => {
                    match require_current(check.as_ref()).await {
                        Ok(()) => authority_misses = 0,
                        Err(NoticeError::Identity) => {
                            return self.terminate(sink, NoticeError::Identity.into()).await;
                        }
                        Err(error) => {
                            authority_misses += 1;
                            if authority_misses >= MAX_AUTHORITY_MISSES {
                                return self.terminate(sink, error.into()).await;
                            }
                        }
                    }
                    // A heartbeat also sweeps for anything a wakeup missed,
                    // so its cursor never skips an undelivered event.
                    let swept = until_cancelled(&cancel, async {
                        match self.catch_up(&inbox, &mut request, sink).await {
                            Ok(true) => {
                                let cursor = request.cursor.clone();
                                Ok(sink.send(HEARTBEAT, json!({"cursor": cursor})).await)
                            }
                            other => other,
                        }
                    })
                    .await;
                    let Some(swept) = swept else {
                        return Ok(StreamEnd::Cancelled);
                    };
                    swept
                }
                () = &mut notified => {
                    notified = Box::pin(Arc::clone(&signal).notified_owned());
                    notified.as_mut().enable();
                    let Some(caught_up) =
                        until_cancelled(&cancel, self.catch_up(&inbox, &mut request, sink)).await
                    else {
                        return Ok(StreamEnd::Cancelled);
                    };
                    caught_up
                }
            };
            match delivered {
                Ok(true) => {}
                Ok(false) => return Ok(StreamEnd::ClientGone),
                Err(error @ EventError::Store(NoticeError::NotFound)) => {
                    return self.terminate(sink, error).await;
                }
                Err(error) => {
                    // Contended or briefly unavailable store: report it and
                    // retry on the next wakeup or heartbeat.
                    let body = json!({"error": error.wire().to_json()});
                    if !sink.send(ERROR, body).await {
                        return Ok(StreamEnd::ClientGone);
                    }
                }
            }
        }
    }

    async fn catch_up<S: EventSink>(
        &self,
        inbox: &str,
        request: &mut ReplayRequest,
        sink: &S,
    ) -> Result<bool, EventError> {
        let batch = self.read_batch(inbox.to_owned(), request.clone()).await?;
        self.push(inbox, request, batch, sink).await
    }

    /// Send a batch and any pages after it, advancing `request.cursor`.
    async fn push<S: EventSink>(
        &self,
        inbox: &str,
        request: &mut ReplayRequest,
        mut batch: ReplayBatch,
        sink: &S,
    ) -> Result<bool, EventError> {
        loop {
            for event in std::mem::take(&mut batch.events) {
                if !sink.send(EVENT, event).await {
                    return Ok(false);
                }
            }
            request.cursor = Some(batch.cursor.clone());
            if !batch.has_more {
                return Ok(true);
            }
            batch = self.read_batch(inbox.to_owned(), request.clone()).await?;
        }
    }

    async fn terminate<S: EventSink>(
        &self,
        sink: &S,
        error: EventError,
    ) -> Result<StreamEnd, EventError> {
        sink.send(TERMINATED, json!({"error": error.wire().to_json()}))
            .await;
        Ok(StreamEnd::Terminated)
    }
}

/// `None` when `cancel` fires before `work` completes.
async fn until_cancelled<T>(
    cancel: &CancellationToken,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => None,
        done = work => Some(done),
    }
}

#[cfg(test)]
mod tests;
