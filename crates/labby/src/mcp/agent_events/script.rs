//! MCP Events for a Code Mode script.
//!
//! A script has no stream of its own, so it reads events in batches: one
//! `events/poll`, or a wait that ends with the first event. Labby asks again
//! while the script waits. An upstream event that is only pushed is collected
//! from its stream for the length of that wait.
//!
//! Every request passes the checks of a direct one on this route and caller, with the request that started the run.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use labby_codemode::EventPoll;
use labby_runtime::error::ToolError;
use rmcp::RoleServer;
use rmcp::model::{CustomNotification, CustomRequest, ErrorCode, ErrorData};
use rmcp::service::RequestContext;
use serde_json::{Map, Value, json};
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::proxy::{AUTHORITY_RECHECK, proxied_name};
use crate::dispatch::agent_events::{
    FORBIDDEN, INVALID_PARAMS, NOT_FOUND, RESOURCE_EXHAUSTED, UNSUPPORTED, recheck_authority,
};
use crate::mcp::server::LabMcpServer;

/// How often a waiting script's events are read, unless the server asks for
/// more time between two reads.
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How long past the end of a wait a read may take.
const LAST_READ: Duration = Duration::from_secs(2);
/// How long a pushed batch stays open after its first event.
const BATCH_WINDOW: Duration = Duration::from_millis(200);
/// Most events, and bytes of them, in one pushed batch.
const MAX_PUSHED_EVENTS: usize = 256;
const MAX_PUSHED_BYTES: usize = 1024 * 1024;

impl LabMcpServer {
    /// Refuse a route or caller without events before anything else, so that
    /// "method not found" can only be an upstream's own answer.
    fn check_script_events(&self, context: &RequestContext<RoleServer>) -> Result<(), ToolError> {
        if !self.events_visible() {
            return Err(ToolError::Sdk {
                sdk_kind: "forbidden".to_owned(),
                message: "events are not available to this Code Mode run: they need Labby's main MCP HTTP route, with events running".to_owned(),
            });
        }
        self.admit_event_request(context)
            .map_err(|error| script_error(&error, None))
    }

    /// Every event this request could list directly, or those of the connected
    /// UPSTREAM alone. A failure of a named upstream is an error.
    pub(in crate::mcp) async fn script_events(
        &self,
        upstream: Option<&str>,
        context: &RequestContext<RoleServer>,
    ) -> Result<Vec<Value>, ToolError> {
        self.check_script_events(context)?;
        if let Some(upstream) = upstream {
            return self
                .named_proxied_events(upstream, context)
                .await
                .map_err(|error| script_error(&error, None));
        }
        let listed = self
            .handle_event_request(CustomRequest::new("events/list", None), context)
            .await
            .map_err(|error| script_error(&error, None))?;
        let Value::Object(mut listed) = listed.0 else {
            return Ok(Vec::new());
        };
        Ok(match listed.remove("events") {
            Some(Value::Array(events)) => events,
            _ => Vec::new(),
        })
    }

    /// Read POLL's event, waiting for a first occurrence if it asks for that.
    pub(in crate::mcp) async fn script_poll(
        &self,
        poll: EventPoll,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ToolError> {
        self.check_script_events(context)?;
        let Some(deadline) = poll.wait_until else {
            return match self.read_events(&poll, context).await {
                Err(error) if only_pushed(&error, &poll.name) => Err(ToolError::InvalidParam {
                    message: format!(
                        "`{}` is only pushed, so there is nothing to read at once; pass `waitMs` to wait for it",
                        poll.name
                    ),
                    param: "waitMs".to_owned(),
                }),
                answer => finished(answer.map_err(|error| script_error(&error, None))?),
            };
        };
        tokio::select! {
            answer = Box::pin(self.wait_for_events(poll, deadline, context)) => answer,
            error = self.authority_lost(context) => Err(error),
            () = context.ct.cancelled() => Err(cancelled()),
        }
    }

    /// Ends once the caller may no longer read events. A direct `events/poll`
    /// is authenticated each time; a wait is one request.
    async fn authority_lost(&self, context: &RequestContext<RoleServer>) -> ToolError {
        let authority = super::context::verified_identity_from_extensions(&context.extensions)
            .and_then(|identity| self.event_authority(identity, context));
        let Some(authority) = authority else {
            return std::future::pending().await;
        };
        let mut misses = 0;
        loop {
            tokio::time::sleep(AUTHORITY_RECHECK).await;
            if let Some(error) = recheck_authority(&authority, &mut misses).await {
                return script_error(&super::event_error(error.into()), None);
            }
        }
    }

    /// One `events/poll` with POLL's fields.
    async fn read_events(
        &self,
        poll: &EventPoll,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ErrorData> {
        let mut params = poll.params.clone();
        params.insert("name".to_owned(), Value::String(poll.name.clone()));
        let request = CustomRequest::new("events/poll", Some(Value::Object(params)));
        Ok(Box::pin(self.handle_event_request(request, context))
            .await?
            .0)
    }

    async fn wait_for_events(
        &self,
        mut poll: EventPoll,
        deadline: Instant,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ToolError> {
        let proxied = proxied_name(Some(&json!({"name": poll.name}))).is_some();
        // Connecting may have used up the wait, and one read is always made.
        let latest = deadline.max(Instant::now()) + LAST_READ;
        let first = self.read_events(&poll, context);
        let mut answer = match tokio::time::timeout_at(latest, first).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(error)) if only_pushed(&error, &poll.name) => {
                return Box::pin(self.script_collect(poll, deadline, false, context)).await;
            }
            Ok(Err(error)) => return Err(script_error(&error, None)),
            Err(_) => {
                return Err(ToolError::Sdk {
                    sdk_kind: "timeout".to_owned(),
                    message: format!(
                        "the server of `{}` did not answer within `waitMs`; no events were read, so the same cursor still holds",
                        poll.name
                    ),
                });
            }
        };
        // It applied to where the wait began. Later reads go on from there, and
        // an event must not become too old between two of them.
        poll.params.remove("maxAgeMs");
        loop {
            if !answer.is_object() {
                return Err(malformed(reached(&poll).as_ref()));
            }
            if Instant::now() >= deadline || has_news(&answer) {
                return finished(answer);
            }
            let Some(cursor) = answer["cursor"].as_str() else {
                // The next read would start from its own "now" and skip what
                // happened in between. Only a stream has no such gap.
                return Box::pin(self.script_collect(poll, deadline, true, context)).await;
            };
            poll.params
                .insert("cursor".to_owned(), Value::String(cursor.to_owned()));
            let asked = answer["nextPollMs"]
                .as_u64()
                .filter(|_| proxied)
                .map_or(Duration::ZERO, Duration::from_millis);
            let left = deadline.saturating_duration_since(Instant::now());
            tokio::time::sleep(asked.max(POLL_INTERVAL).min(left)).await;
            let early = asked > left;
            let read = self.read_events(&poll, context);
            answer = match tokio::time::timeout_at(deadline + LAST_READ, read).await {
                Ok(Ok(answer)) => answer,
                // The last read comes sooner than the server asked for. It may
                // refuse that, and the cursor of the answer before still holds.
                Ok(Err(error)) if early && script_error(&error, None).kind() == "rate_limited" => {
                    return finished(answer);
                }
                Ok(Err(error)) => return Err(script_error(&error, reached(&poll).as_ref())),
                // The cursor of the last answer still holds.
                Err(_) => return finished(answer),
            };
        }
    }

    /// Collect one batch of an upstream event from its stream. ONLY_WAY says
    /// that polling works but gives no cursor, so that only a stream can wait.
    async fn script_collect(
        &self,
        poll: EventPoll,
        deadline: Instant,
        only_way: bool,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ToolError> {
        let mut params = poll.params;
        let limit = params
            .remove("maxEvents")
            .and_then(|count| count.as_u64())
            .and_then(|count| usize::try_from(count).ok())
            .map_or(MAX_PUSHED_EVENTS, |count| count.clamp(1, MAX_PUSHED_EVENTS));
        let cancel = context.ct.child_token();
        let batch = Arc::new(Batch::new(limit, &params, cancel.clone()));
        let received = self.receive_proxied_events(
            &poll.name,
            Value::Object(params),
            context,
            cancel.clone(),
            {
                let batch = Arc::clone(&batch);
                move |notification| {
                    batch.take(notification);
                    std::future::ready(true)
                }
            },
        );
        let close = async {
            if tokio::time::timeout_at(deadline, batch.first.notified())
                .await
                .is_ok()
            {
                tokio::time::sleep(BATCH_WINDOW).await;
            }
            cancel.cancel();
            std::future::pending::<()>().await;
        };
        let outcome = tokio::select! {
            outcome = received => outcome,
            () = close => unreachable!("closing the batch ends the stream, which ends the select"),
        };
        if context.ct.is_cancelled() {
            return Err(cancelled());
        }
        if only_way
            && let Err(error) = &outcome
            && (error.code == ErrorCode(UNSUPPORTED) || error.code == ErrorCode::METHOD_NOT_FOUND)
        {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "the server gives no cursor for `{}`, and its stream cannot be used here, so a wait could miss events; read it without `waitMs`",
                    poll.name
                ),
                param: "waitMs".to_owned(),
            });
        }
        batch.finish(outcome)
    }
}

/// The cursor that a wait has reached.
fn reached(poll: &EventPoll) -> Option<String> {
    poll.params
        .get("cursor")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// An `events/poll` result as a script gets it.
fn finished(answer: Value) -> Result<Value, ToolError> {
    let Value::Object(mut fields) = answer else {
        return Err(malformed(None));
    };
    Ok(json!({
        "events": fields.remove("events").filter(Value::is_array).unwrap_or_else(|| json!([])),
        "cursor": fields.remove("cursor"),
        "truncated": fields.get("truncated") == Some(&Value::Bool(true)),
        "hasMore": fields.get("hasMore") == Some(&Value::Bool(true)),
    }))
}

fn malformed(reached: Option<&String>) -> ToolError {
    let error =
        ErrorData::internal_error("the server's `events/poll` result is not an object", None);
    script_error(&error, reached)
}

/// Whether the event is one that its server does not let clients poll.
fn only_pushed(error: &ErrorData, name: &str) -> bool {
    let undeliverable = error.code == ErrorCode(UNSUPPORTED)
        && error.data.as_ref().is_none_or(|data| {
            data["value"]
                .as_str()
                .is_none_or(|mode| mode.eq_ignore_ascii_case("poll"))
        });
    (undeliverable || error.code == ErrorCode::METHOD_NOT_FOUND)
        && proxied_name(Some(&json!({"name": name}))).is_some()
}

/// Whether an answer is worth ending a wait for.
fn has_news(answer: &Value) -> bool {
    answer["events"]
        .as_array()
        .is_some_and(|events| !events.is_empty())
        || answer["hasMore"] == true
        || answer["truncated"] == true
}

/// One batch of pushed events.
struct Batch {
    limit: usize,
    state: Mutex<BatchState>,
    first: Notify,
    /// Ends the stream once the batch is full.
    full: CancellationToken,
}

#[derive(Default)]
struct BatchState {
    opened: bool,
    events: Vec<Value>,
    bytes: usize,
    cursor: Value,
    truncated: bool,
    has_more: bool,
    terminated: Option<Value>,
}

impl Batch {
    fn new(limit: usize, params: &Map<String, Value>, full: CancellationToken) -> Self {
        Self {
            limit,
            state: Mutex::new(BatchState {
                cursor: params.get("cursor").cloned().unwrap_or_default(),
                ..BatchState::default()
            }),
            first: Notify::new(),
            full,
        }
    }

    fn take(&self, notification: CustomNotification) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let params = notification.params.unwrap_or_default();
        match notification.method.as_str() {
            "notifications/events/active" => {
                state.opened = true;
                state.truncated |= params["truncated"] == true;
            }
            "notifications/events/event" => {
                let bytes = serde_json::to_vec(&params).map_or(0, |bytes| bytes.len());
                if !state.events.is_empty() && state.bytes + bytes > MAX_PUSHED_BYTES {
                    // Left for the next read, which goes on from the cursor
                    // of the last event in this batch.
                    state.has_more = true;
                    self.full.cancel();
                    return;
                }
                state.bytes += bytes;
                if let Some(cursor) = params.get("cursor") {
                    state.cursor = cursor.clone();
                }
                state.events.push(params);
                if state.events.len() >= self.limit {
                    state.has_more = true;
                    self.full.cancel();
                }
                self.first.notify_one();
                return;
            }
            "notifications/events/terminated" => {
                state.terminated = Some(params["error"].clone());
                return;
            }
            _ => {}
        }
        if let Some(cursor) = params.get("cursor").filter(|cursor| !cursor.is_null()) {
            state.cursor = cursor.clone();
        }
    }

    /// The batch as a poll answers. What was collected counts more than how
    /// the stream ended: the next read meets a lasting failure again.
    fn finish(&self, outcome: Result<(), ErrorData>) -> Result<Value, ToolError> {
        let state = std::mem::take(&mut *self.state.lock().unwrap_or_else(PoisonError::into_inner));
        if state.events.is_empty() {
            let reached = state.cursor.as_str().map(str::to_owned);
            outcome.map_err(|error| script_error(&error, reached.as_ref()))?;
            if let Some(error) = state.terminated {
                let error = ErrorData::new(
                    ErrorCode(
                        error["code"]
                            .as_i64()
                            .and_then(|code| i32::try_from(code).ok())
                            .unwrap_or(ErrorCode::INTERNAL_ERROR.0),
                    ),
                    error["message"]
                        .as_str()
                        .unwrap_or("the event stream ended")
                        .to_owned(),
                    error.get("data").cloned(),
                );
                return Err(script_error(&error, reached.as_ref()));
            }
            if !state.opened {
                return Err(ToolError::Sdk {
                    sdk_kind: "timeout".to_owned(),
                    message:
                        "the event stream did not open within `waitMs`; nothing was waited for"
                            .to_owned(),
                });
            }
        }
        Ok(json!({
            "events": state.events,
            "cursor": state.cursor,
            "truncated": state.truncated,
            "hasMore": state.has_more,
        }))
    }
}

fn cancelled() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "cancelled".to_owned(),
        message: "the Code Mode run was cancelled".to_owned(),
    }
}

/// An event error under the kind that the script's other errors use. REACHED
/// is the cursor of a wait that had already begun.
fn script_error(error: &ErrorData, reached: Option<&String>) -> ToolError {
    let detail = error
        .data
        .as_ref()
        .and_then(|data| data["kind"].as_str())
        .unwrap_or_default();
    let kind = match (error.code.0, detail) {
        (INVALID_PARAMS, _) => "invalid_param",
        (NOT_FOUND, _) | (_, "not_found") => "not_found",
        (FORBIDDEN, _) => "forbidden",
        (RESOURCE_EXHAUSTED, _) | (_, "rate_limited") => "rate_limited",
        (UNSUPPORTED, _) => "invalid_param",
        (_, "unavailable" | "busy" | "deadline") => "unavailable",
        _ => "upstream_error",
    };
    let mut message = error.message.to_string();
    if error.code.0 == UNSUPPORTED {
        message.push_str(
            "; this server's events cannot be read from a script unless it allows `poll`, or `push` over a connection that Labby keeps per caller",
        );
    }
    if let Some(reached) = reached {
        message.push_str("; to go on without missing events, pass the cursor `");
        message.push_str(reached);
        message.push('`');
    }
    ToolError::Sdk {
        sdk_kind: kind.to_owned(),
        message,
    }
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;
