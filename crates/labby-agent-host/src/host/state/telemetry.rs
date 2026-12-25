//! OpenTelemetry data about an owner's sessions: AHP's `ahp-otlp:` channels.
//!
//! It is made from the actions the host commits, only while a client of the
//! owner is subscribed, and tells what ran and for how long: identifiers, tool
//! names, models and counts, but no text of the session. A client can send it
//! on to a collector others read, which adds up what it gets: a turn that goes
//! on after a failure counts only what is new.

use std::collections::HashSet;

use ahp::reducers::apply_action_to_chat;
use ahp_types::actions::StateAction;
use ahp_types::errors::json_rpc_error_codes as rpc_codes;
use ahp_types::state::{Turn, TurnState};
use serde_json::{Value, json};

use super::{ConnId, Core, RpcError, action, notification, rpc_error};
use crate::host::dispatchable::{Kind, chat_id_of, session_id_of};

const LOGS: &str = "ahp-otlp://logs";
const TRACES: &str = "ahp-otlp://traces";
const METRICS: &str = "ahp-otlp://metrics";
/// The names of the bands of OTLP's `SeverityNumber`, four numbers each.
const LEVELS: [&str; 6] = ["trace", "debug", "info", "warn", "error", "fatal"];
const DEBUG: usize = 5;
const INFO: usize = 9;
const ERROR: usize = 17;

/// Longest value of an attribute, in bytes. Clients and agents choose most.
const MOST_VALUE: usize = 200;

/// What a chat has told of its open turn.
#[derive(Debug, Default)]
pub(super) struct Told {
    /// The turn whose start was told.
    turn: Option<String>,
    /// Set when the turn goes on after it failed.
    resumed: Option<Resumed>,
}

#[derive(Debug, Clone, Copy)]
struct Resumed {
    at: i128,
    /// What it had used before.
    input: i64,
    output: i64,
}

/// What a channel URI asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    /// Log records of this `SeverityNumber` and above.
    Logs(usize),
    Traces,
    Metrics,
}

fn signal_of(uri: &str) -> Option<Signal> {
    match uri {
        TRACES => return Some(Signal::Traces),
        METRICS => return Some(Signal::Metrics),
        LOGS => return Some(Signal::Logs(0)),
        _ => {}
    }
    let level = uri.strip_prefix(LOGS)?.strip_prefix("?level=")?;
    let band = LEVELS
        .iter()
        .position(|name| name.eq_ignore_ascii_case(level))?;
    Some(Signal::Logs(band * 4 + 1))
}

pub(in crate::host) fn is_telemetry(uri: &str) -> bool {
    signal_of(uri).is_some()
}

/// Why there is no such channel, for a kind of which the host has none or
/// other ones.
pub(super) fn why_not(uri: &str) -> Option<&'static str> {
    if uri.starts_with("ahp-canvas:") {
        return Some("no agent this host can run offers canvases");
    }
    (uri.starts_with("ahp-otlp:") && !is_telemetry(uri)).then_some(
        "the telemetry channels are ahp-otlp://logs, which takes ?level= with trace, debug, \
         info, warn, error or fatal, ahp-otlp://traces and ahp-otlp://metrics",
    )
}

/// Refuse the subscriptions of a new connection for telemetry the host does
/// not have. Leaving one out would look like a channel without a snapshot.
pub(super) fn check(uris: &[String]) -> Result<(), RpcError> {
    let wrong = |uri: &&String| uri.starts_with("ahp-otlp:") && !is_telemetry(uri);
    let Some(uri) = uris.iter().find(wrong) else {
        return Ok(());
    };
    let why = why_not(uri).unwrap_or_default();
    Err(rpc_error(
        rpc_codes::INVALID_PARAMS,
        format!("channel not found: {uri}; {why}"),
    ))
}

/// `InitializeResult.telemetry`.
pub(super) fn capabilities() -> Value {
    json!({"logs": format!("{LOGS}{{?level}}"), "traces": TRACES, "metrics": METRICS})
}

/// OTLP attributes. Those without a value are left out, and those whose value
/// is no name: it is long, or has a space as a title or a command does.
fn attributes(pairs: &[(&str, Option<&str>)]) -> Vec<Value> {
    pairs
        .iter()
        .filter_map(|(key, value)| {
            let is_name = |value: &&str| {
                let odd = |c: char| c.is_whitespace() || c.is_control();
                value.len() <= MOST_VALUE && !value.contains(odd)
            };
            let value = value.filter(is_name)?;
            Some(json!({"key": key, "value": {"stringValue": value}}))
        })
        .collect()
}

/// One event of a session, before it is a log record.
struct Event<'a> {
    severity: usize,
    body: &'static str,
    turn: Option<&'a str>,
    more: Vec<(&'a str, Option<&'a str>)>,
}

/// What an action says happened.
fn event(action: &StateAction) -> Option<Event<'_>> {
    let (severity, body, turn, more) = match action {
        StateAction::SessionReady(_) => (INFO, "session ready", None, Vec::new()),
        StateAction::SessionCreationFailed(failed) => {
            let kind = Some(failed.error.error_type.as_str());
            let more = vec![("error.type", kind)];
            (ERROR, "session creation failed", None, more)
        }
        StateAction::ChatTurnStarted(turn) => {
            (INFO, "turn started", Some(&turn.turn_id), Vec::new())
        }
        StateAction::ChatTurnResume(turn) => {
            (INFO, "turn resumed", Some(&turn.turn_id), Vec::new())
        }
        StateAction::ChatTurnComplete(turn) => {
            (INFO, "turn completed", Some(&turn.turn_id), Vec::new())
        }
        StateAction::ChatTurnCancelled(turn) => {
            (INFO, "turn cancelled", Some(&turn.turn_id), Vec::new())
        }
        StateAction::ChatError(failed) => {
            let more = vec![("error.type", Some(failed.part.error.error_type.as_str()))];
            (ERROR, "turn failed", Some(&failed.turn_id), more)
        }
        StateAction::ChatToolCallStart(call) => {
            // Then its name is its title, which can hold a command or a file.
            let labby = call.meta.as_ref().and_then(|meta| meta.get("labby"));
            let unnamed = labby.is_some_and(|labby| labby["unnamed"] == true);
            let name = (!unnamed).then_some(call.tool_name.as_str());
            let more = vec![
                ("ahp.tool_call.id", Some(call.tool_call_id.as_str())),
                ("tool.name", name),
            ];
            (DEBUG, "tool call started", Some(&call.turn_id), more)
        }
        StateAction::ChatToolCallComplete(call) => {
            let (severity, body) = if call.result.success {
                (DEBUG, "tool call completed")
            } else {
                (ERROR, "tool call failed")
            };
            let more = vec![("ahp.tool_call.id", Some(call.tool_call_id.as_str()))];
            (severity, body, Some(&call.turn_id), more)
        }
        _ => return None,
    };
    Some(Event {
        severity,
        body,
        turn: turn.map(String::as_str),
        more,
    })
}

/// The start and end of a turn that is over, in nanoseconds. `None` when a
/// client gave times that OTLP has no numbers for.
fn times(turn: &Turn, resumed: Option<Resumed>) -> Option<(u64, u64)> {
    let (start, end) = match resumed {
        Some(resumed) => (resumed.at, jiff::Timestamp::now().as_nanosecond()),
        None => {
            let start: jiff::Timestamp = turn.started_at.as_ref()?.parse().ok()?;
            let took = i128::from(turn.duration?.max(0)) * 1_000_000;
            (start.as_nanosecond(), start.as_nanosecond() + took)
        }
    };
    Some((u64::try_from(start).ok()?, u64::try_from(end).ok()?))
}

/// A random identifier: OTLP has 32 digits for a trace and 16 for a span.
fn random_hex(digits: usize) -> String {
    let mut hex = uuid::Uuid::new_v4().simple().to_string();
    // Its last half has more random bits than its first.
    hex.drain(..hex.len() - digits);
    hex
}

fn span(turn: &Turn, (start, end): (u64, u64), attributes: &[Value]) -> Value {
    let mut span = json!({
        "traceId": random_hex(32),
        "spanId": random_hex(16),
        "name": "turn",
        // Internal: a whole turn is the host's own work.
        "kind": 1,
        "startTimeUnixNano": start.to_string(),
        "endTimeUnixNano": end.to_string(),
        "attributes": attributes,
    });
    if turn.state == TurnState::Error {
        span["status"] = json!({"code": 2});
    }
    span
}

/// How long a turn took and the tokens it used, each as a delta.
fn metrics(
    turn: &Turn,
    resumed: Option<Resumed>,
    (start, end): (u64, u64),
    shared: &[Value],
) -> Vec<Value> {
    let metric = |name: &str, unit: &str, points: Vec<(u64, Option<&str>)>| {
        let points: Vec<Value> = points
            .into_iter()
            .map(|(value, kind)| {
                let mut attributes = shared.to_vec();
                attributes.extend(self::attributes(&[("gen_ai.token.type", kind)]));
                json!({
                    "startTimeUnixNano": start.to_string(),
                    "timeUnixNano": end.to_string(),
                    "asInt": value.to_string(),
                    "attributes": attributes,
                })
            })
            .collect();
        json!({"name": name, "unit": unit, "sum": {
            "aggregationTemporality": 1, "isMonotonic": true, "dataPoints": points,
        }})
    };
    let mut metrics = vec![metric(
        "ahp.turn.duration",
        "ms",
        vec![(end.saturating_sub(start) / 1_000_000, None)],
    )];
    let usage = turn.usage.as_ref();
    let before = resumed.map_or((0, 0), |resumed| (resumed.input, resumed.output));
    let tokens: Vec<_> = [
        (
            usage.and_then(|usage| usage.input_tokens),
            before.0,
            "input",
        ),
        (
            usage.and_then(|usage| usage.output_tokens),
            before.1,
            "output",
        ),
    ]
    .into_iter()
    .filter_map(|(count, before, kind)| {
        let new = u64::try_from(count?.saturating_sub(before)).unwrap_or(0);
        Some((new, Some(kind)))
    })
    .collect();
    if !tokens.is_empty() {
        metrics.push(metric("ahp.turn.tokens", "{token}", tokens));
    }
    metrics
}

impl Core {
    /// A chat goes, and with it the turn that is open in it.
    pub(super) fn observe_end(&mut self, chat: &str) {
        let Some(entry) = self.chats.get_mut(chat) else {
            return;
        };
        let Some(turn) = &entry.state.active_turn else {
            return;
        };
        let cancel = action(json!({
            "type": "chat/turnCancelled",
            "turnId": turn.id,
            "duration": super::elapsed_ms(&turn.started_at),
        }));
        apply_action_to_chat(&mut entry.state, &cancel);
        self.record_step(chat, &cancel);
        self.observe(chat, Kind::Chat, &cancel);
    }

    /// Keep what the end of a turn is told with. Returns whether the action is
    /// news, and what is known of a turn that was resumed.
    fn note(&mut self, chat: &str, action: &StateAction) -> (bool, Option<Resumed>) {
        let Some(entry) = self.chats.get_mut(chat) else {
            return (true, None);
        };
        match action {
            StateAction::ChatTurnStarted(turn) => {
                // A cut that the agent refused opens the turn again.
                let again = entry.told.turn.as_deref() == Some(&turn.turn_id);
                if !again {
                    entry.told = Told {
                        turn: Some(turn.turn_id.clone()),
                        resumed: None,
                    };
                }
                (!again, None)
            }
            StateAction::ChatTurnResume(turn) => {
                let usage = entry.state.active_turn.as_ref();
                let usage = usage.and_then(|turn| turn.usage.as_ref());
                entry.told = Told {
                    turn: Some(turn.turn_id.clone()),
                    resumed: Some(Resumed {
                        at: jiff::Timestamp::now().as_nanosecond(),
                        input: usage.and_then(|usage| usage.input_tokens).unwrap_or(0),
                        output: usage.and_then(|usage| usage.output_tokens).unwrap_or(0),
                    }),
                };
                (true, None)
            }
            StateAction::ChatTurnComplete(_)
            | StateAction::ChatTurnCancelled(_)
            | StateAction::ChatError(_) => (true, std::mem::take(&mut entry.told).resumed),
            _ => (true, None),
        }
    }

    /// Tell the owner's telemetry clients about an action that was applied.
    pub(super) fn observe(&mut self, channel: &str, kind: Kind, action: &StateAction) {
        if !matches!(kind, Kind::Session | Kind::Chat) {
            return;
        }
        let (is_new, resumed) = self.note(channel, action);
        if !is_new || self.telemetry_subs.is_empty() {
            return;
        }
        // A notice between turns is shown as one, but no agent ran.
        let is_turn = |event: &Event<'_>| {
            let notice = |turn: &str| turn.starts_with(crate::map::NOTICE_TURN);
            !event.turn.is_some_and(notice)
        };
        let Some(event) = event(action).filter(is_turn) else {
            return;
        };
        let to = self.telemetry_clients(channel);
        let session = self.session_of(channel).unwrap_or_default();
        let session = self.shown_in(&session);
        // What runs a further chat of a session is no session to a client.
        if kind == Kind::Session && session != channel {
            return;
        }
        if to.is_empty() {
            return;
        }
        let mut pairs = vec![
            ("ahp.session.id", session_id_of(&session)),
            ("ahp.chat.id", chat_id_of(channel)),
            ("ahp.turn.id", event.turn),
        ];
        pairs.extend(event.more);
        let known = attributes(&pairs);
        let record = json!({
            "timeUnixNano": jiff::Timestamp::now().as_nanosecond().to_string(),
            "severityNumber": event.severity,
            "severityText": LEVELS[event.severity / 4].to_uppercase(),
            "body": {"stringValue": event.body},
            "attributes": known,
        });
        let logs = json!({"resourceLogs": [
            {"resource": resource(), "scopeLogs": [{"scope": scope(), "logRecords": [record]}]},
        ]});
        let over = matches!(
            action,
            StateAction::ChatTurnComplete(_)
                | StateAction::ChatTurnCancelled(_)
                | StateAction::ChatError(_)
        );
        let turn = self
            .chats
            .get(channel)
            .filter(|_| over)
            .and_then(|chat| chat.state.turns.last())
            .filter(|turn| Some(turn.id.as_str()) == event.turn)
            .and_then(|turn| Some((turn, times(turn, resumed)?)));
        let (spans, sums) = turn.map_or((None, None), |(turn, times)| {
            let model = turn.usage.as_ref().and_then(|usage| usage.model.as_deref());
            let mut known = known;
            let state = match turn.state {
                TurnState::Complete => "complete",
                TurnState::Cancelled => "cancelled",
                TurnState::Error => "error",
            };
            known.extend(attributes(&[
                ("ahp.turn.state", Some(state)),
                ("gen_ai.response.model", model),
            ]));
            (
                Some(
                    json!({"resourceSpans": [{"resource": resource(), "scopeSpans": [
                        {"scope": scope(), "spans": [span(turn, times, &known)]},
                    ]}]}),
                ),
                Some(
                    json!({"resourceMetrics": [{"resource": resource(), "scopeMetrics": [
                        {"scope": scope(), "metrics": metrics(turn, resumed, times, &known)},
                    ]}]}),
                ),
            )
        });
        for (conn, uri) in to {
            let (method, payload) = match signal_of(&uri) {
                Some(Signal::Logs(least)) if event.severity >= least => {
                    ("otlp/exportLogs", Some(&logs))
                }
                Some(Signal::Traces) => ("otlp/exportTraces", spans.as_ref()),
                Some(Signal::Metrics) => ("otlp/exportMetrics", sums.as_ref()),
                _ => continue,
            };
            if let Some(payload) = payload {
                let message = notification(method, json!({"channel": uri, "payload": payload}));
                self.send_on(conn, &uri, message, None);
            }
        }
    }

    /// The telemetry subscriptions of the owner of a session or chat.
    fn telemetry_clients(&self, channel: &str) -> Vec<(ConnId, String)> {
        let Some(owner) = self.channel_owner(channel) else {
            return Vec::new();
        };
        let own = |conn: &&ConnId| {
            let entry = self.conns.get(conn);
            entry.is_some_and(|entry| &entry.owner == owner)
        };
        self.telemetry_subs
            .iter()
            .flat_map(|(uri, subs)| subs.iter().filter(own).map(|conn| (*conn, uri.clone())))
            .collect()
    }

    pub(super) fn telemetry_subs_mut(&mut self, uri: &str) -> &mut HashSet<ConnId> {
        // The URIs differ in the case of a level at most, so there are few.
        self.telemetry_subs.entry(uri.to_owned()).or_default()
    }
}

fn resource() -> Value {
    json!({"attributes": attributes(&[("service.name", Some("labby-agent-host"))])})
}

fn scope() -> Value {
    json!({"name": "labby-agent-host", "version": env!("CARGO_PKG_VERSION")})
}
