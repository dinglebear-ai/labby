//! OpenTelemetry data about an owner's sessions: AHP's `ahp-otlp:` channels.
//!
//! It is made from the actions the host commits, only while a client of the
//! owner is subscribed, and tells what ran and for how long: identifiers, tool
//! names, models and counts, but no text of the session. A client can send it
//! on to a collector others read.

use std::collections::HashSet;

use ahp_types::actions::StateAction;
use ahp_types::state::{Turn, TurnState};
use serde_json::{Value, json};

use super::{ConnId, Core, notification};
use crate::host::dispatchable::{Kind, session_id_of};

const LOGS: &str = "ahp-otlp://logs";
const TRACES: &str = "ahp-otlp://traces";
const METRICS: &str = "ahp-otlp://metrics";
/// The names of the bands of OTLP's `SeverityNumber`, four numbers each.
const LEVELS: [&str; 6] = ["trace", "debug", "info", "warn", "error", "fatal"];
const DEBUG: usize = 5;
const INFO: usize = 9;
const ERROR: usize = 17;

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

/// `InitializeResult.telemetry`.
pub(super) fn capabilities() -> Value {
    json!({"logs": format!("{LOGS}{{?level}}"), "traces": TRACES, "metrics": METRICS})
}

/// OTLP attributes; those without a value are left out.
fn attributes(pairs: &[(&str, Option<&str>)]) -> Vec<Value> {
    pairs
        .iter()
        .filter_map(|(key, value)| {
            value.map(|value| json!({"key": key, "value": {"stringValue": value}}))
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
            // Without a name of its own a call has its title, which can hold
            // a command or a file.
            let name = Some(call.tool_name.as_str()).filter(|name| *name != call.display_name);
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

/// The start and end of a turn that is over, in nanoseconds.
fn times(turn: &Turn) -> Option<(i128, i128)> {
    let start: jiff::Timestamp = turn.started_at.as_ref()?.parse().ok()?;
    let start = start.as_nanosecond();
    Some((start, start + i128::from(turn.duration?.max(0)) * 1_000_000))
}

/// A random identifier: OTLP has 32 digits for a trace and 16 for a span.
fn random_hex(digits: usize) -> String {
    let mut hex = uuid::Uuid::new_v4().simple().to_string();
    // Its last half has more random bits than its first.
    hex.drain(..hex.len() - digits);
    hex
}

fn span(turn: &Turn, (start, end): (i128, i128), attributes: &[Value]) -> Value {
    json!({
        "traceId": random_hex(32),
        "spanId": random_hex(16),
        "name": "turn",
        // Internal: a whole turn is the host's own work.
        "kind": 1,
        "startTimeUnixNano": start.to_string(),
        "endTimeUnixNano": end.to_string(),
        "attributes": attributes,
        "status": {"code": if turn.state == TurnState::Error { 2 } else { 1 }},
    })
}

/// How long a turn took and the tokens it used, each as a delta.
fn metrics(turn: &Turn, (start, end): (i128, i128), shared: &[Value]) -> Vec<Value> {
    let metric = |name: &str, unit: &str, points: Vec<(i64, Option<&str>)>| {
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
        vec![(turn.duration.unwrap_or_default().max(0), None)],
    )];
    let usage = turn.usage.as_ref();
    let tokens: Vec<_> = [
        (usage.and_then(|usage| usage.input_tokens), "input"),
        (usage.and_then(|usage| usage.output_tokens), "output"),
    ]
    .into_iter()
    .filter_map(|(count, kind)| Some((count?.max(0), Some(kind))))
    .collect();
    if !tokens.is_empty() {
        metrics.push(metric("ahp.turn.tokens", "{token}", tokens));
    }
    metrics
}

impl Core {
    /// Tell the owner's telemetry clients about an action that was applied.
    pub(super) fn observe(&mut self, channel: &str, kind: Kind, action: &StateAction) {
        if !matches!(kind, Kind::Session | Kind::Chat) || self.telemetry_subs.is_empty() {
            return;
        }
        let Some(event) = event(action) else {
            return;
        };
        let to = self.telemetry_clients(channel);
        let session = self.session_of(channel).unwrap_or_default();
        if to.is_empty() {
            return;
        }
        let mut pairs = vec![
            ("ahp.session.id", session_id_of(&session)),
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
            .and_then(|turn| Some((turn, times(turn)?)));
        let (spans, sums) = turn.map_or((None, None), |(turn, times)| {
            let model = turn.usage.as_ref().and_then(|usage| usage.model.as_deref());
            let mut known = known;
            known.extend(attributes(&[("gen_ai.response.model", model)]));
            (
                Some(
                    json!({"resourceSpans": [{"resource": resource(), "scopeSpans": [
                        {"scope": scope(), "spans": [span(turn, times, &known)]},
                    ]}]}),
                ),
                Some(
                    json!({"resourceMetrics": [{"resource": resource(), "scopeMetrics": [
                        {"scope": scope(), "metrics": metrics(turn, times, &known)},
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
