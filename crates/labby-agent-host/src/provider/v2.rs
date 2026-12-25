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
//! - the message a chunk belongs to, and that a cursor is of v2, under
//!   [`MARK`];
//! - the title and description of a permission request, which stay on it.
//!
//! An update with no v1 form goes on as the agent sent it, so nothing is
//! dropped. ACP v2 is a draft; its Rust types are in the `v2` module of
//! `agent-client-protocol`.

use std::collections::{HashMap, HashSet};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v2::schema::{Implementation, InitializeRequest};
use base64::Engine as _;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use super::process::HISTORY_LOADED_METHOD;
use crate::{AgentHostError, Result, Turnstile};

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
/// Most bytes of content kept for one tool call beyond its first block, and
/// for all of a session's calls. v1 sends a call's whole content again with
/// each change, so these also bound what a chunk costs.
const MAX_CALL_BYTES: usize = 4 << 20;
const MAX_SESSION_BYTES: usize = 64 << 20;
/// Stands for the content a tool call had no room for.
const LEFT_OUT: &str = "[more content left out: too much to keep]";
/// Longest streamed text kept for a tool call's block or a terminal, in
/// characters. The mapper shows 20,000, so how a command ended still fits.
const MAX_TEXT: usize = 19_900;
/// Most user message ids kept from one stretch of work.
const MAX_MESSAGES: usize = 256;

pub(super) type Reply = oneshot::Sender<(std::result::Result<Value, Value>, Turnstile)>;

/// Tells that an answer is in line, by the drop of its [`Turnstile`].
pub(super) type InLine = oneshot::Receiver<()>;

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
        "session": {"promptSuggestions": {}, "rewind": {}},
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
        for name in [
            "additionalDirectories",
            "archive",
            "delete",
            "fork",
            "options",
            "systemPrompt",
            "title",
        ] {
            if let Some(value) = session.get(name).filter(|value| value.is_object()) {
                offered[name] = value.clone();
            }
        }
        capabilities["sessionCapabilities"] = offered;
        capabilities["promptCapabilities"] = present(&session["prompt"]);
        capabilities["mcpCapabilities"] = present(&session["mcp"]);
    }
    if let Some(auth) = result["capabilities"].get("auth") {
        capabilities["auth"] = auth.clone();
    }
    if let Some(quota) = result["capabilities"].get("quota") {
        capabilities["quota"] = quota.clone();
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

/// Answer a prompt. Returns what tells that the answer is in line.
fn answer(reply: Reply, outcome: Value) -> Option<InLine> {
    let (turnstile, opened) = Turnstile::new();
    reply.send((Ok(outcome), turnstile)).ok().map(|()| opened)
}

fn update_notice(session_id: &str, update: Value) -> Notice {
    (
        UPDATE_METHOD.to_owned(),
        json!({"sessionId": session_id, "update": update}),
    )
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
    /// Prompts the agent took, waiting for the work they started to end.
    held: Vec<Reply>,
    /// Of the prompts the last update answered.
    opened: Vec<InLine>,
    /// User messages since foreground work last ended.
    messages: HashSet<String>,
    /// The last work to end since a prompt was last sent.
    ended: Option<Ended>,
    /// A cancel was sent since a prompt was last sent.
    cancelled: bool,
    /// The `idle` of the work a cancel stopped has yet to come.
    stopping: bool,
    /// The work now going on, or the last to end, was there before the prompt
    /// last sent.
    earlier: bool,
    calls: HashMap<String, Call>,
    terminals: HashMap<String, Terminal>,
    usage: Map<String, Value>,
}

#[derive(Debug, Default)]
struct Call {
    /// The agent's content blocks, as v2 has them.
    content: Vec<Value>,
    /// About how many bytes they hold.
    bytes: usize,
    /// [`LEFT_OUT`] stands at their end, and nothing more is kept.
    full: bool,
    /// The work it was in ended without it. The agent may never say how the
    /// call did, so it makes room for new ones.
    left: bool,
}

impl Call {
    /// A call with these blocks, or as many as fit in `room` bytes.
    fn with(blocks: Vec<Value>, room: usize) -> Self {
        let mut call = Self::default();
        for block in blocks {
            call.push(block, room);
        }
        call
    }

    /// Add a chunk. Text goes on where the last block left off, as one stream.
    /// Whether that changed anything.
    fn append(&mut self, added: Value, room: usize) -> bool {
        let is_text = |block: &Value| {
            text(block, "type") == Some("content")
                && text(&block["content"], "type") == Some("text")
        };
        if !self.full
            && is_text(&added)
            && let Some(last) = self.content.last_mut().filter(|last| is_text(last))
            && let Value::String(held) = &mut last["content"]["text"]
        {
            let before = held.len();
            let changed = append_text(held, text(&added["content"], "text").unwrap_or_default());
            self.bytes += held.len().saturating_sub(before);
            return changed;
        }
        self.push(added, room)
    }

    /// Add a block of its own. One there is no room for ends the content, and
    /// says so.
    fn push(&mut self, block: Value, room: usize) -> bool {
        if self.full || block.is_null() {
            return false;
        }
        let bytes = self.bytes + size_of(&block);
        let fits = self.content.is_empty() || bytes <= MAX_CALL_BYTES;
        if self.content.len() < MAX_BLOCKS && fits && bytes <= room {
            self.content.push(block);
            self.bytes = bytes;
        } else {
            self.content.push(text_content(LEFT_OUT));
            self.full = true;
        }
        true
    }
}

/// About how many bytes a value takes.
fn size_of(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len(),
        Value::Array(items) => items.iter().map(size_of).sum(),
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| key.len() + size_of(value))
            .sum(),
        _ => 8,
    }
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
                // Nothing the adapter sent asks for these, so nothing waits.
                let _no_order = session.settle(&json!({"stopReason": "cancelled"}));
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
            "session/new" | "session/fork" | "session/load" | "session/resume" => {
                open_params(&mut params, stdio)?;
                if method == "session/load" {
                    name = "session/resume";
                    params["replayFrom"] = json!({"type": "start"});
                }
                // A fork's `sessionId` is the session it copies.
                let named = text(&params, "sessionId").filter(|_| method != "session/fork");
                Asked::Setup(named.map(str::to_owned))
            }
            "session/set_config_option" => {
                if params.get("type").is_none() {
                    params["type"] = json!("id");
                }
                Asked::Setup(text(&params, "sessionId").map(str::to_owned))
            }
            "session/options" => Asked::Setup(None),
            "session/prompt" => {
                let id = text(&params, "sessionId").unwrap_or_default().to_owned();
                let session = self.session(&id);
                session.ended = None;
                session.cancelled = false;
                session.earlier = session.busy;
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
            // A prompt it settles here can have started all the same.
            session.stopping |= session.busy || !session.held.is_empty();
            if !session.busy {
                // Nothing the adapter sent asks for these, so nothing waits.
                let _no_order = session.settle(&json!({"stopReason": "cancelled"}));
            }
        }
    }

    /// The agent took a prompt: answer it as v1 does, once its work has ended.
    /// Returns what tells that an answer given now is in line.
    pub(super) fn prompt_taken(
        &mut self,
        session_id: &str,
        result: &Value,
        reply: Reply,
    ) -> Option<InLine> {
        let Some(session) = self.sessions.get_mut(session_id) else {
            // Closed since the prompt was sent.
            return answer(reply, json!({"stopReason": "cancelled"}));
        };
        let message_id = text(result, "messageId").map(str::to_owned);
        let within = |ids: &HashSet<String>| message_id.as_ref().is_some_and(|id| ids.contains(id));
        let over = match &session.ended {
            // Its work ended before this answer came.
            Some(ended) if within(&ended.messages) => Some(ended.outcome.clone()),
            _ if session.busy || within(&session.messages) => None,
            Some(ended) if ended.messages.is_empty() && !session.earlier => {
                Some(ended.outcome.clone())
            }
            _ if session.cancelled => {
                session.stopping = true;
                Some(json!({"stopReason": "cancelled"}))
            }
            _ => None,
        };
        match over {
            Some(outcome) => answer(reply, outcome),
            None => {
                session.held.push(reply);
                None
            }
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

    /// What tells that the answers which the last update of a session gave are
    /// in line.
    pub(super) fn opened(&mut self, session_id: &str) -> Vec<InLine> {
        let session = self.sessions.get_mut(session_id);
        session.map_or_else(Vec::new, |session| std::mem::take(&mut session.opened))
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
            "tool_call_content_chunk" => session.call_chunk(&update).into_iter().collect(),
            "terminal_update" | "terminal_output_chunk" => session.terminal(update),
            "usage_update" => vec![session.usage(update)],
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
    /// Answer every prompt held for the work that ended. What the adapter sent
    /// after that can wait for the answers to be in line.
    fn settle(&mut self, outcome: &Value) -> Vec<InLine> {
        let answers = self.held.drain(..);
        answers
            .filter_map(|reply| answer(reply, outcome.clone()))
            .collect()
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
        // Work the agent had lost sight of can have been the prompt's.
        let working = self.busy || (self.told == Some("unknown") && !self.held.is_empty());
        let ended = told == "idle" && working;
        match told {
            "idle" => self.busy = false,
            "running" => {
                self.earlier &= self.busy;
                self.busy = true;
            }
            _ => {}
        }
        if ended || (told != "idle" && self.told != Some(told)) {
            let mut said = json!({"sessionId": session_id, "state": told});
            if ended {
                let mut outcome = json!({
                    "stopReason": text(update, "stopReason").unwrap_or("end_turn"),
                });
                if let Some(quota) = update.pointer("/_meta/quota") {
                    // What it used by model, subagents included.
                    outcome["_meta"] = json!({"quota": quota});
                    said["_meta"] = json!({"quota": quota});
                }
                for key in ["usage", "error"] {
                    if let Some(value) = update.get(key).filter(|value| !value.is_null()) {
                        outcome[key] = value.clone();
                        said[key] = value.clone();
                    }
                }
                said["stopReason"] = outcome["stopReason"].clone();
                // The end of work a cancel stopped says nothing about a
                // prompt sent after that cancel.
                let stopped = std::mem::take(&mut self.stopping);
                if !stopped || self.cancelled || outcome["stopReason"] != "cancelled" {
                    self.opened = self.settle(&outcome);
                    self.ended = Some(Ended {
                        messages: std::mem::take(&mut self.messages),
                        outcome,
                    });
                }
                for call in self.calls.values_mut() {
                    call.left = true;
                }
                // Those of finished calls, which can report after them.
                let shown: HashSet<&str> = self
                    .calls
                    .values()
                    .flat_map(|call| terminals_of(&call.content))
                    .collect();
                self.terminals.retain(|id, _| shown.contains(id.as_str()));
            }
            notices.push((AGENT_STATE_METHOD.to_owned(), said));
        }
        if told == "idle" {
            // Whatever a cancel stopped is over, also when it was never seen
            // to start.
            self.stopping = false;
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
            // One too many, so that what is left out shows.
            blocks
                .iter()
                .take(MAX_BLOCKS + 1)
                .cloned()
                .collect::<Vec<_>>()
        });
        if let Some(fields) = update.as_object_mut() {
            fields.retain(|_, value| !value.is_null());
            fields.remove("content");
        }
        if let Some(status) = &status {
            update["status"] = json!(status);
        }
        let changed = content.is_some();
        let room = self.make_room(&id, content.iter().flatten().map(size_of).sum());
        let tracked = self.calls.contains_key(&id) || self.calls.len() < MAX_TRACKED;
        let mut shown = None;
        if tracked {
            let call = self.calls.entry(id.clone()).or_default();
            call.left = false;
            if let Some(content) = content {
                *call = Call::with(content, room);
            }
            if changed {
                shown = Some(self.shown(&id));
            }
        } else if let Some(content) = content {
            shown = Some(self.v1_content(&Call::with(content, MAX_SESSION_BYTES).content));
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

    /// More content for a tool call, as an update with all it has now. `None`
    /// when it has all it can hold.
    fn call_chunk(&mut self, update: &Value) -> Option<Value> {
        let id = text(update, "toolCallId").unwrap_or_default().to_owned();
        let added = update.get("content").cloned().unwrap_or(Value::Null);
        let room = self.make_room(&id, size_of(&added));
        let shown = if self.calls.contains_key(&id) || self.calls.len() < MAX_TRACKED {
            let call = self.calls.entry(id.clone()).or_default();
            call.left = false;
            if !call.append(added, room) && update.get("_meta").is_none() {
                return None;
            }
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
        Some(whole)
    }

    /// How many bytes of content the session's other calls leave for this one,
    /// which wants `more`. Calls left unfinished go when that is too few.
    fn make_room(&mut self, id: &str, more: usize) -> usize {
        let own = self.calls.get(id).map_or(0, |call| call.bytes);
        let held: usize = self.calls.values().map(|call| call.bytes).sum();
        let room = MAX_SESSION_BYTES.saturating_sub(held - own);
        if own + more <= room && self.calls.len() < MAX_TRACKED {
            return room;
        }
        self.drop_left(id);
        let held: usize = self.calls.values().map(|call| call.bytes).sum();
        MAX_SESSION_BYTES.saturating_sub(held - own)
    }

    /// Forget the calls left unfinished, except `id`.
    fn drop_left(&mut self, id: &str) {
        let calls = self.calls.iter();
        let left: Vec<String> = calls
            .filter(|(other, call)| *other != id && call.left)
            .map(|(other, _)| other.clone())
            .collect();
        for call in left {
            self.drop_call(&call);
        }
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
            self.drop_left("");
            if self.terminals.len() >= MAX_TRACKED {
                return vec![update];
            }
        }
        let changed = self.terminals.entry(id.clone()).or_default().patch(&update);
        let calls: Vec<String> = self.calls_with(&id).map(str::to_owned).collect();
        if calls.is_empty() {
            return vec![update];
        }
        if !changed && update.get("_meta").is_none() {
            return Vec::new();
        }
        calls
            .into_iter()
            .map(|call| {
                let content = self.shown(&call);
                let mut shown = json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call,
                    "content": content,
                });
                if let Some(meta) = update.get("_meta") {
                    shown["_meta"] = meta.clone();
                }
                shown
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
}

impl Terminal {
    /// Whether what it shows can have changed.
    fn patch(&mut self, update: &Value) -> bool {
        if text(update, "sessionUpdate") == Some("terminal_output_chunk") {
            let before = self.output.len();
            self.write(text(update, "data").unwrap_or_default());
            return self.output.len() != before;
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
        true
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

/// Append to streamed text, up to [`MAX_TEXT`]. Whether that changed it.
fn append_text(held: &mut String, more: &str) -> bool {
    let room = (MAX_TEXT + 1).saturating_sub(held.chars().count());
    if room == 0 || more.is_empty() {
        return false;
    }
    held.extend(more.chars().take(room));
    if let Some((end, _)) = held.char_indices().nth(MAX_TEXT) {
        held.truncate(end);
        held.push_str(CUT);
    }
    true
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
/// as its text. Without a patch it is both texts of the edit when Happier sent
/// them beside it, else what happened to each file.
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
    let texts = &block["_meta"]["happier"];
    if let [only] = changes
        && let (Some(path), Some(new)) = (text(only, "path"), text(texts, "newText"))
    {
        let mut edit = json!({"type": "diff", "path": path, "newText": new});
        // v1 takes a diff with no old text for a new file.
        if text(only, "operation") != Some("add") {
            edit["oldText"] = json!(text(texts, "oldText").unwrap_or_default());
        }
        return edit;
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
    // Not `lines`, which would drop the `\r` of a file that has them.
    for line in patch.split_terminator('\n') {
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
