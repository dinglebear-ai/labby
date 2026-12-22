//! ACP v2 at the edge of an adapter process.
//!
//! The mapper and the rest of the runtime speak ACP v1. For an agent that took
//! version 2 at `initialize`, a [`Translator`] turns what the host sends into
//! v2 and what the agent sends back into the v1 messages the mapper already
//! reads. Three facts have no v1 form:
//!
//! - what the agent's foreground is doing goes to the mapper as
//!   [`AGENT_STATE_METHOD`], and a `session/prompt` answer is held until the
//!   work it started has ended, which is when a v1 agent answers it;
//! - the message a chunk belongs to, under [`MARK`];
//! - the title and description of a permission request, which stay on it.
//!
//! An update with no v1 form goes on as the agent sent it, so nothing is
//! dropped. ACP v2 is a draft; its Rust types are in the `v2` module of
//! `agent-client-protocol`.

use std::collections::{HashMap, HashSet, VecDeque};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v2::schema::{Implementation, InitializeRequest};
use base64::Engine as _;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use super::process::HISTORY_LOADED_METHOD;
use crate::{AgentHostError, Result};

/// Notification method for a change in what a v2 agent's foreground does:
/// `state` is `running`, `idle` or `unknown`, and an `idle` one says how the
/// work ended (`stopReason`, `usage`, `error`).
pub(crate) const AGENT_STATE_METHOD: &str = "_labby/agent_state";

/// Field of a translated update or permission request with what the mapper
/// needs and v1 has no place for. Clients never see it.
pub(crate) const MARK: &str = "_labby";

pub(super) const UPDATE_METHOD: &str = "session/update";
/// How a v2 agent withdraws a request it made.
pub(super) const CANCEL_REQUEST_METHOD: &str = "$/cancel_request";

/// Most tool calls, and most terminals, whose content one session keeps.
const MAX_TRACKED: usize = 1024;
/// Most content blocks kept for one tool call.
const MAX_BLOCKS: usize = 256;
/// Longest streamed text kept for a tool call's block or a terminal, in bytes.
const MAX_TEXT: usize = 80_000;
/// Most compactions whose last status is kept.
const MAX_COMPACTIONS: usize = 64;
/// Most user message ids kept from one stretch of work.
const MAX_MESSAGES: usize = 256;

type Reply = oneshot::Sender<std::result::Result<Value, Value>>;

/// A message for the event channel: a notification's method and params.
pub(super) type Notice = (String, Value);

/// What an answer is for, so it can be turned into its v1 form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Asked {
    /// Nothing in it differs.
    Plain,
    /// It lists the options and commands of a session, which `session/new`
    /// has yet to name.
    Setup(Option<String>),
    /// A prompt of this adapter session.
    Prompt(String),
}

/// `initialize` offering version 2.
pub(super) fn initialize_params() -> Result<Value> {
    let info = Implementation::new("labby-agent-host", env!("CARGO_PKG_VERSION"));
    let mut params = serde_json::to_value(InitializeRequest::new(ProtocolVersion::V2, info))?;
    params["capabilities"] = json!({
        "elicitation": {"form": {}, "url": {}},
        "session": {"promptSuggestions": {}},
    });
    Ok(params)
}

/// A v2 `initialize` answer with its capabilities where v1 has them.
pub(super) fn v1_view(result: &Value) -> Value {
    let session = &result["capabilities"]["session"];
    let mut capabilities = json!({});
    if session.is_object() {
        // `session: {}` promises these.
        capabilities["loadSession"] = json!(true);
        let mut offered = json!({"resume": {}, "close": {}, "list": {}});
        for name in ["archive", "systemPrompt"] {
            if let Some(value) = session.get(name).filter(|value| value.is_object()) {
                offered[name] = value.clone();
            }
        }
        capabilities["sessionCapabilities"] = offered;
        capabilities["promptCapabilities"] = present(&session["prompt"]);
        capabilities["mcpCapabilities"] = present(&session["mcp"]);
    }
    json!({
        "protocolVersion": result["protocolVersion"],
        "agentInfo": result["info"],
        "agentCapabilities": capabilities,
        "authMethods": result.get("authMethods").cloned().unwrap_or_else(|| json!([])),
        "_meta": result["_meta"],
    })
}

/// The capabilities an object names, as booleans.
fn present(offered: &Value) -> Value {
    let names = offered.as_object().into_iter().flatten();
    names
        .map(|(name, value)| (name.clone(), json!(value.is_object())))
        .collect::<Map<_, _>>()
        .into()
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn update_notice(session_id: &str, update: Value) -> Notice {
    (
        UPDATE_METHOD.to_owned(),
        json!({"sessionId": session_id, "update": update}),
    )
}

/// A prompt the agent took, waiting for the work it started to end.
#[derive(Debug)]
struct Held {
    message_id: Option<String>,
    reply: Reply,
}

/// A stretch of foreground work that ended.
#[derive(Debug)]
struct Ended {
    /// The user messages the agent put in during it.
    messages: HashSet<String>,
    /// How it ended, as a v1 prompt answer.
    outcome: Value,
}

#[derive(Debug, Default)]
struct Session {
    /// Foreground work is going on, also when it waits for the person or the
    /// agent has lost sight of it.
    busy: bool,
    /// The state last told to the mapper.
    told: Option<&'static str>,
    held: Vec<Held>,
    /// User messages since foreground work last ended.
    messages: HashSet<String>,
    /// The last work to end since a prompt was last sent.
    ended: Option<Ended>,
    /// A cancel was sent since a prompt was last sent.
    cancelled: bool,
    calls: HashMap<String, Call>,
    terminals: HashMap<String, Terminal>,
    usage: Map<String, Value>,
    /// The last status of each compaction, oldest first.
    compactions: VecDeque<(String, String)>,
}

#[derive(Debug, Default)]
struct Call {
    /// The agent's content blocks, as v2 has them.
    content: Vec<Value>,
}

#[derive(Debug, Default)]
struct Terminal {
    output: String,
    /// The start of a character whose other bytes have yet to come.
    partial: Vec<u8>,
    /// How it exited, when not with success.
    exit: Option<String>,
}

/// The v2 side of one adapter connection.
#[derive(Debug, Default)]
pub(super) struct Translator {
    sessions: HashMap<String, Session>,
    /// Counter for ids of tool calls that stand for a permission request.
    standalone: u64,
}

/// A `session/new`, `session/resume` or `session/set_config_option`
/// answer as v1 has it, and the commands it lists as their own update.
pub(super) fn setup(session_id: Option<&str>, result: &mut Value) -> Option<Notice> {
    config_options(result);
    let commands = result
        .as_object_mut()
        .and_then(|fields| fields.remove("availableCommands"))
        .filter(Value::is_array)?;
    let session_id = text(result, "sessionId").or(session_id)?;
    Some(update_notice(
        session_id,
        json!({"sessionUpdate": "available_commands_update", "availableCommands": commands}),
    ))
}

impl Translator {
    fn session(&mut self, id: &str) -> &mut Session {
        self.sessions.entry(id.to_owned()).or_default()
    }

    /// Drop the sessions `keep` does not name. A prompt they still wait on is
    /// answered as cancelled.
    pub(super) fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.sessions.retain(|id, session| {
            let kept = keep(id);
            if !kept {
                session.settle(&json!({"stopReason": "cancelled"}));
            }
            kept
        });
    }

    /// The process is gone: whoever waits for a held prompt learns it as from
    /// any other request.
    pub(super) fn clear(&mut self) {
        self.sessions.clear();
    }

    /// A v1 request as v2 has it, and what its answer is for.
    pub(super) fn request(
        &mut self,
        method: &str,
        mut params: Value,
        stdio: bool,
    ) -> Result<(String, Value, Asked)> {
        let mut name = method;
        let asked = match method {
            "session/new" | "session/load" | "session/resume" => {
                open_params(&mut params, stdio)?;
                if method == "session/load" {
                    name = "session/resume";
                    params["replayFrom"] = json!({"type": "start"});
                }
                Asked::Setup(text(&params, "sessionId").map(str::to_owned))
            }
            "session/set_config_option" => {
                if params.get("type").is_none() {
                    params["type"] = json!("id");
                }
                Asked::Setup(text(&params, "sessionId").map(str::to_owned))
            }
            "session/prompt" => {
                let id = text(&params, "sessionId").unwrap_or_default().to_owned();
                let session = self.session(&id);
                session.ended = None;
                session.cancelled = false;
                Asked::Prompt(id)
            }
            _ => Asked::Plain,
        };
        Ok((name.to_owned(), params, asked))
    }

    /// The host sends a `session/cancel`. Work that is going on ends with an
    /// `idle`; a prompt that started none yet never will.
    pub(super) fn cancel(&mut self, session_id: &str) {
        if let Some(session) = self.sessions.get_mut(session_id) {
            session.cancelled = true;
            if !session.busy {
                session.settle(&json!({"stopReason": "cancelled"}));
            }
        }
    }

    /// The agent took a prompt: answer it as v1 does, once its work has ended.
    pub(super) fn prompt_taken(&mut self, session_id: &str, result: &Value, reply: Reply) {
        let session = self.session(session_id);
        let message_id = text(result, "messageId").map(str::to_owned);
        let within = |ids: &HashSet<String>| message_id.as_ref().is_some_and(|id| ids.contains(id));
        let over = match &session.ended {
            // Its work ended before this answer came.
            Some(ended) if within(&ended.messages) => Some(ended.outcome.clone()),
            _ if session.busy || within(&session.messages) => None,
            Some(ended) if ended.messages.is_empty() => Some(ended.outcome.clone()),
            _ => session
                .cancelled
                .then(|| json!({"stopReason": "cancelled"})),
        };
        match over {
            Some(outcome) => {
                let _receiver_gone = reply.send(Ok(outcome));
            }
            None => session.held.push(Held { message_id, reply }),
        }
    }

    /// A `session/request_permission` as v1 has it, with v2's `title` and
    /// `description` still on it.
    pub(super) fn permission(&mut self, params: &mut Value) {
        let subject = params.get("subject").cloned().unwrap_or(Value::Null);
        let session_id = text(params, "sessionId").unwrap_or_default().to_owned();
        let named = match text(&subject, "type") {
            Some("tool_call") => subject.get("toolCall").cloned(),
            Some("command") => text(&subject, "toolCallId").map(|id| json!({"toolCallId": id})),
            _ => None,
        };
        let standalone = named.is_none();
        let known = named
            .as_ref()
            .and_then(|call| text(call, "toolCallId"))
            .is_some_and(|id| self.session(&session_id).calls.contains_key(id));
        let mut call = match named {
            Some(call) => self.session(&session_id).call_update(call),
            None => {
                self.standalone += 1;
                json!({"toolCallId": format!("labby-permission-{}", self.standalone)})
            }
        };
        if text(&subject, "type") == Some("command") {
            call["kind"] = json!("execute");
            let mut input = json!({"command": subject["command"]});
            if let Some(cwd) = subject.get("cwd").filter(|cwd| cwd.is_string()) {
                input["cwd"] = cwd.clone();
            }
            call["rawInput"] = input;
            if !known {
                call["title"] = subject["command"].clone();
            }
        } else if standalone {
            call["title"] = params["title"].clone();
        }
        params["toolCall"] = call;
        params[MARK] = json!({"standalone": standalone});
    }

    /// A `session/update` as the v1 messages that say the same.
    pub(super) fn update(&mut self, params: Value) -> Vec<Notice> {
        let Some(session_id) = text(&params, "sessionId").map(str::to_owned) else {
            return vec![(UPDATE_METHOD.to_owned(), params)];
        };
        let Some(update) = params.get("update").filter(|update| update.is_object()) else {
            return vec![(UPDATE_METHOD.to_owned(), params)];
        };
        let update = update.clone();
        let kind = text(&update, "sessionUpdate")
            .unwrap_or_default()
            .to_owned();
        let session = self.session(&session_id);
        let updates = match kind.as_str() {
            "state_update" => return session.state(&session_id, &update, params),
            "replay_complete" => {
                session.messages.clear();
                let over = json!({"sessionId": session_id});
                return vec![(HISTORY_LOADED_METHOD.to_owned(), over)];
            }
            "agent_message" | "agent_message_chunk" => messages("agent_message_chunk", update),
            "agent_thought" | "agent_thought_chunk" => messages("agent_thought_chunk", update),
            "user_message" | "user_message_chunk" => {
                if let Some(id) = text(&update, "messageId")
                    && session.messages.len() < MAX_MESSAGES
                {
                    session.messages.insert(id.to_owned());
                }
                messages("user_message_chunk", update)
            }
            "tool_call_update" => vec![session.call_update(update)],
            "tool_call_content_chunk" => vec![session.call_chunk(&update)],
            "terminal_update" | "terminal_output_chunk" => session.terminal(update),
            "usage_update" => vec![session.usage(update)],
            "compaction_update" => vec![session.compaction(update)],
            "plan_update" if text(&update["plan"], "type") != Some("items") => {
                // It replaces the list shown for the same plan, if any.
                let gone = json!({
                    "sessionUpdate": "plan_removed",
                    "planId": update["plan"]["planId"],
                });
                vec![gone, update]
            }
            "config_option_update" => {
                let mut update = update;
                config_options(&mut update);
                vec![update]
            }
            _ => vec![update],
        };
        // What the agent put beside the update stays with its last part.
        let mut rest = params;
        let last = updates.len().saturating_sub(1);
        updates
            .into_iter()
            .enumerate()
            .map(|(index, update)| {
                if index < last {
                    return update_notice(&session_id, update);
                }
                rest["update"] = update;
                (UPDATE_METHOD.to_owned(), std::mem::take(&mut rest))
            })
            .collect()
    }
}

impl Session {
    /// Answer every prompt held for the work that ended.
    fn settle(&mut self, outcome: &Value) {
        for held in self.held.drain(..) {
            tracing::debug!(message_id = ?held.message_id, "ACP v2 prompt settled");
            let _receiver_gone = held.reply.send(Ok(outcome.clone()));
        }
    }

    /// Tell the mapper about a change of state. A repeated one is no news, but
    /// goes on to clients when it carries more than the state.
    fn state(&mut self, session_id: &str, update: &Value, params: Value) -> Vec<Notice> {
        let state = text(update, "state").unwrap_or_default();
        let known = matches!(state, "running" | "requires_action" | "idle" | "unknown");
        let mut notices = Vec::new();
        let told = match state {
            "idle" => "idle",
            "unknown" => "unknown",
            // One from a newer ACP is busy too, never idle.
            _ => "running",
        };
        let was_busy = self.busy;
        match told {
            "idle" => self.busy = false,
            "running" => self.busy = true,
            _ => {}
        }
        let ended = told == "idle" && was_busy;
        if ended || (told != "idle" && self.told != Some(told)) {
            let mut said = json!({"sessionId": session_id, "state": told});
            if ended {
                let mut outcome = json!({
                    "stopReason": text(update, "stopReason").unwrap_or("end_turn"),
                });
                for key in ["usage", "error"] {
                    if let Some(value) = update.get(key).filter(|value| !value.is_null()) {
                        outcome[key] = value.clone();
                        said[key] = value.clone();
                    }
                }
                said["stopReason"] = outcome["stopReason"].clone();
                self.settle(&outcome);
                self.ended = Some(Ended {
                    messages: std::mem::take(&mut self.messages),
                    outcome,
                });
            }
            notices.push((AGENT_STATE_METHOD.to_owned(), said));
        }
        self.told = Some(told);
        let more = update.as_object().is_some_and(|fields| {
            fields.contains_key("_meta") || fields.contains_key("background")
        });
        if !known || more {
            notices.push((UPDATE_METHOD.to_owned(), params));
        }
        notices
    }

    /// A tool call update with v1's statuses and the whole content the call
    /// has now. `null` clears a field in v2 and says nothing in v1.
    fn call_update(&mut self, mut update: Value) -> Value {
        let Some(id) = text(&update, "toolCallId").map(str::to_owned) else {
            return update;
        };
        let status = update.get("status").map(|status| match status.as_str() {
            Some("cancelled") => "failed".to_owned(),
            Some("paused") => "in_progress".to_owned(),
            Some(status) => status.to_owned(),
            None => "pending".to_owned(),
        });
        let was_cancelled = text(&update, "status") == Some("cancelled");
        let content = update.get("content").map(|content| {
            let blocks = content.as_array().map_or(&[][..], Vec::as_slice);
            blocks.iter().take(MAX_BLOCKS).cloned().collect::<Vec<_>>()
        });
        if let Some(fields) = update.as_object_mut() {
            fields.retain(|_, value| !value.is_null());
            fields.remove("content");
        }
        if let Some(status) = &status {
            update["status"] = json!(status);
        }
        let changed = content.is_some();
        let tracked = self.calls.contains_key(&id) || self.calls.len() < MAX_TRACKED;
        let mut shown = None;
        if tracked {
            let call = self.calls.entry(id.clone()).or_default();
            if let Some(content) = content {
                call.content = content;
            }
            if changed {
                shown = Some(self.shown(&id));
            }
        } else if let Some(content) = content {
            shown = Some(self.v1_content(&content));
        }
        if was_cancelled {
            let blocks = shown.get_or_insert_with(|| self.shown(&id));
            if blocks.is_empty() {
                blocks.push(text_content("The tool was cancelled"));
            }
        }
        if let Some(shown) = shown {
            update["content"] = Value::Array(shown);
        }
        if matches!(status.as_deref(), Some("completed" | "failed")) {
            self.drop_call(&id);
        }
        update
    }

    /// More content for a tool call, as an update with all it has now.
    fn call_chunk(&mut self, update: &Value) -> Value {
        let id = text(update, "toolCallId").unwrap_or_default().to_owned();
        let added = update.get("content").cloned().unwrap_or(Value::Null);
        let shown = if self.calls.contains_key(&id) || self.calls.len() < MAX_TRACKED {
            let call = self.calls.entry(id.clone()).or_default();
            append_block(&mut call.content, added);
            self.shown(&id)
        } else {
            self.v1_content(&[added])
        };
        let mut whole = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "content": shown,
        });
        if let Some(meta) = update.get("_meta") {
            whole["_meta"] = meta.clone();
        }
        whole
    }

    /// Forget a finished call, and its terminals unless another call has them.
    fn drop_call(&mut self, id: &str) {
        let Some(call) = self.calls.remove(id) else {
            return;
        };
        for terminal in terminals_of(&call.content) {
            if self.calls_with(terminal).next().is_none() {
                self.terminals.remove(terminal);
            }
        }
    }

    fn calls_with<'a>(&'a self, terminal: &'a str) -> impl Iterator<Item = &'a str> {
        self.calls
            .iter()
            .filter(move |(_, call)| terminals_of(&call.content).any(|id| id == terminal))
            .map(|(id, _)| id.as_str())
    }

    fn shown(&self, call: &str) -> Vec<Value> {
        self.calls
            .get(call)
            .map(|call| self.v1_content(&call.content))
            .unwrap_or_default()
    }

    fn v1_content(&self, blocks: &[Value]) -> Vec<Value> {
        blocks
            .iter()
            .filter_map(|block| match text(block, "type") {
                Some("diff") => Some(diff(block)),
                // An empty one shows nothing until it has output.
                Some("terminal") => self
                    .terminals
                    .get(text(block, "terminalId")?)
                    .and_then(Terminal::shown),
                _ => Some(block.clone()),
            })
            .collect()
    }

    /// An agent's terminal changed: show it in the calls that have it. One no
    /// call has yet goes on as sent.
    fn terminal(&mut self, update: Value) -> Vec<Value> {
        let Some(id) = text(&update, "terminalId").map(str::to_owned) else {
            return vec![update];
        };
        if !self.terminals.contains_key(&id) && self.terminals.len() >= MAX_TRACKED {
            return vec![update];
        }
        self.terminals.entry(id.clone()).or_default().patch(&update);
        let calls: Vec<String> = self.calls_with(&id).map(str::to_owned).collect();
        if calls.is_empty() {
            return vec![update];
        }
        calls
            .into_iter()
            .map(|call| {
                let content = self.shown(&call);
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call,
                    "content": content,
                })
            })
            .collect()
    }

    /// v1 reports the whole usage each time; v2 only what changed.
    fn usage(&mut self, update: Value) -> Value {
        let Value::Object(fields) = update else {
            return update;
        };
        let meta = fields.get("_meta").cloned();
        for (key, value) in fields {
            if value.is_null() {
                self.usage.remove(&key);
            } else if key != "_meta" {
                self.usage.insert(key, value);
            }
        }
        let mut whole = self.usage.clone();
        whole.extend(meta.map(|meta| ("_meta".to_owned(), meta)));
        whole.into()
    }

    /// A compaction update that leaves its status out has not changed it.
    fn compaction(&mut self, mut update: Value) -> Value {
        let Some(id) = text(&update, "compactionId").map(str::to_owned) else {
            return update;
        };
        let last = self.compactions.iter().position(|(known, _)| *known == id);
        let last = last.and_then(|index| self.compactions.remove(index));
        let status = match (text(&update, "status"), last) {
            (Some(status), _) => status.to_owned(),
            (None, Some((_, status))) => status,
            (None, None) => return update,
        };
        update["status"] = json!(status);
        if self.compactions.len() >= MAX_COMPACTIONS {
            self.compactions.pop_front();
        }
        self.compactions.push_back((id, status));
        update
    }
}

impl Terminal {
    fn patch(&mut self, update: &Value) {
        if text(update, "sessionUpdate") == Some("terminal_output_chunk") {
            self.write(text(update, "data").unwrap_or_default());
            return;
        }
        if let Some(output) = update.get("output") {
            self.output.clear();
            self.partial.clear();
            self.write(text(output, "data").unwrap_or_default());
        }
        if let Some(exit) = update.get("exitStatus") {
            let code = exit.get("exitCode").and_then(Value::as_i64);
            self.exit = match (text(exit, "signal"), code) {
                (Some(signal), _) => Some(format!("[stopped by {signal}]")),
                (None, Some(code)) if code != 0 => Some(format!("[exit code {code}]")),
                _ => None,
            };
        }
    }

    /// Add base64 output bytes, which can end inside a character.
    fn write(&mut self, data: &str) {
        let bytes = match base64::engine::general_purpose::STANDARD.decode(data) {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(%error, "ACP v2 terminal output is not base64");
                return;
            }
        };
        self.partial.extend(bytes);
        while !self.partial.is_empty() {
            match std::str::from_utf8(&self.partial) {
                Ok(valid) => {
                    append_text(&mut self.output, valid);
                    self.partial.clear();
                }
                Err(error) => {
                    let valid = String::from_utf8_lossy(&self.partial[..error.valid_up_to()]);
                    append_text(&mut self.output, &valid);
                    let Some(bad) = error.error_len() else {
                        self.partial.drain(..error.valid_up_to());
                        return;
                    };
                    append_text(&mut self.output, "\u{fffd}");
                    self.partial.drain(..error.valid_up_to() + bad);
                }
            }
        }
    }

    fn shown(&self) -> Option<Value> {
        let output = self.output.trim_end_matches('\n');
        let shown = match (&self.exit, output.is_empty()) {
            (Some(exit), true) => exit.clone(),
            (Some(exit), false) => format!("{output}\n{exit}"),
            (None, true) => return None,
            (None, false) => self.output.clone(),
        };
        Some(text_content(&shown))
    }
}

const CUT: &str = "\n[truncated]";

/// Append to streamed text, up to [`MAX_TEXT`].
fn append_text(held: &mut String, more: &str) {
    if held.len() > MAX_TEXT {
        return;
    }
    held.push_str(more);
    if held.len() > MAX_TEXT {
        let mut end = MAX_TEXT;
        while !held.is_char_boundary(end) {
            end -= 1;
        }
        held.truncate(end);
        held.push_str(CUT);
    }
}

/// Add a chunk to a call's content. Text goes on where the last block left
/// off, as one stream.
fn append_block(content: &mut Vec<Value>, added: Value) {
    let is_text = |block: &Value| {
        text(block, "type") == Some("content") && text(&block["content"], "type") == Some("text")
    };
    if is_text(&added)
        && let Some(last) = content.last_mut().filter(|last| is_text(last))
        && let Value::String(held) = &mut last["content"]["text"]
    {
        append_text(held, text(&added["content"], "text").unwrap_or_default());
        return;
    }
    if content.len() < MAX_BLOCKS && !added.is_null() {
        content.push(added);
    }
}

fn terminals_of(content: &[Value]) -> impl Iterator<Item = &str> {
    content
        .iter()
        .filter(|block| text(block, "type") == Some("terminal"))
        .filter_map(|block| text(block, "terminalId"))
}

fn text_content(body: &str) -> Value {
    json!({"type": "content", "content": {"type": "text", "text": body}})
}

/// A v2 diff in v1 content: a file it only adds as a v1 diff, any other patch
/// as its text, and without a patch what happened to each file.
fn diff(block: &Value) -> Value {
    let changes = block["changes"].as_array().map_or(&[][..], Vec::as_slice);
    if let Some(patch) = text(&block["patch"], "text") {
        if let [only] = changes
            && text(only, "operation") == Some("add")
            && let Some(path) = text(only, "path")
        {
            return json!({"type": "diff", "path": path, "newText": added_text(patch)});
        }
        return text_content(patch);
    }
    let lines: Vec<String> = changes
        .iter()
        .map(|change| {
            let path = text(change, "path").unwrap_or("a file");
            let from = text(change, "oldPath").unwrap_or("a file");
            match text(change, "operation") {
                Some("add") => format!("Added {path}"),
                Some("delete") => format!("Deleted {path}"),
                Some("modify") => format!("Modified {path}"),
                Some("move") => format!("Moved {from} to {path}"),
                Some("copy") => format!("Copied {from} to {path}"),
                Some(other) => format!("Changed {path} ({other})"),
                None => format!("Changed {path}"),
            }
        })
        .collect();
    text_content(&lines.join("\n"))
}

/// The lines a Git patch adds, from its hunks only: its header has a `+++`
/// line of its own.
fn added_text(patch: &str) -> String {
    let mut body = String::new();
    let mut in_hunk = false;
    for line in patch.lines() {
        if line.starts_with("@@") {
            in_hunk = true;
        } else if in_hunk && let Some(added) = line.strip_prefix('+') {
            body.push_str(added);
            body.push('\n');
        } else if line.starts_with('\\') {
            // "\ No newline at end of file"
            body.pop();
        }
    }
    body
}

/// Move `configId` to v1's `id`. An option of a type v1 lacks is left out, as
/// it could not be set.
fn config_options(holder: &mut Value) {
    let Some(options) = holder
        .get_mut("configOptions")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    options.retain_mut(|option| {
        if !matches!(text(option, "type"), Some("select" | "boolean")) {
            tracing::debug!(kind = ?text(option, "type"), "ACP config option type not known");
            return false;
        }
        let Some(fields) = option.as_object_mut() else {
            return false;
        };
        let id = fields.remove("configId");
        fields.extend(id.map(|id| ("id".to_owned(), id)));
        true
    });
}

/// The params that open a session: v2 names the stdio transport, which its
/// agents need not take, and the mode of a system prompt.
fn open_params(params: &mut Value, stdio: bool) -> Result<()> {
    let servers = params.get_mut("mcpServers").and_then(Value::as_array_mut);
    for server in servers.into_iter().flatten() {
        if text(server, "type").is_none() {
            server["type"] = json!("stdio");
        }
        if text(server, "type") == Some("stdio") && !stdio {
            return Err(AgentHostError::InvalidRequest(format!(
                "the agent does not run stdio MCP servers, such as {}",
                server["name"]
            )));
        }
    }
    if let Some(prompt) = params.get_mut("systemPrompt")
        && prompt.is_object()
        && prompt.get("mode").is_none()
    {
        prompt["mode"] = json!("append");
    }
    Ok(())
}

/// A v2 message, whole or one more chunk, as v1 chunks that say which message
/// they belong to. Text comes first; other blocks follow one by one.
fn messages(chunk: &str, update: Value) -> Vec<Value> {
    let whole = !text(&update, "sessionUpdate").is_some_and(|kind| kind.ends_with("_chunk"));
    let mark = json!({"message": update["messageId"], "replace": whole});
    let one = |content: Value| {
        let mut one = update.clone();
        one["sessionUpdate"] = json!(chunk);
        one["content"] = content;
        one[MARK] = mark.clone();
        one
    };
    let blocks = match update.get("content") {
        // A chunk's one block, or a message with no content of its own to say.
        Some(Value::Array(blocks)) if whole => blocks,
        Some(content) if !whole => return vec![one(content.clone())],
        _ => return vec![update],
    };
    let (texts, others): (Vec<&Value>, Vec<&Value>) = blocks
        .iter()
        .partition(|block| text(block, "type") == Some("text"));
    let mut found = Vec::new();
    if !texts.is_empty() {
        let body: String = texts
            .iter()
            .filter_map(|block| text(block, "text"))
            .collect();
        found.push(one(json!({"type": "text", "text": body})));
    }
    found.extend(others.into_iter().map(|block| one(block.clone())));
    if found.is_empty() {
        return vec![update];
    }
    found
}
