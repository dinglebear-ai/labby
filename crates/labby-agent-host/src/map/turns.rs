//! One chat's ACP `session/update` stream as AHP chat actions, for live and
//! replayed updates alike.
//!
//! Ported from hydra-ahp's `src/bridge/mapping.ts` and `turns.ts` (MIT,
//! Copyright (c) 2026 Sam Magnuson, <https://github.com/smagnuso/hydra-ahp>).
//! Left out are its Hydra-only parts: Hydra's own turn and prompt events,
//! link rewriting, the edit store, inline image files and opencode's
//! `todowrite` plan. Actions are built as JSON in the wire shape, as the
//! original does; [`super`] parses them into `StateAction`s.

use std::collections::{HashMap, VecDeque};

use ahp_types::state::{ActiveTurn, ResponsePart};
use serde_json::{Map, Value, json};

use super::{prompt, proposed};
use crate::client_tools;
use crate::provider::MARK;

/// Longest tool output kept in a result, in characters.
const MAX_OUTPUT_CHARS: usize = 20_000;

const CONTENT_KINDS: &[&str] = &[
    "agent_message_chunk",
    "agent_thought_chunk",
    "tool_call",
    "tool_call_update",
    "plan",
    "plan_update",
    "plan_removed",
];

/// A field of a JSON object, or null.
pub(super) fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&Value::Null)
}

/// A string field, if it is one.
pub(super) fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// Milliseconds as an ISO 8601 timestamp.
pub(super) fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_string()
}

/// The current time in milliseconds.
pub(super) fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Whether a replayed message is Claude's note that the person stopped the reply
/// above it.
fn is_interruption(message: &str) -> bool {
    let message = message.trim();
    message.starts_with("[Request interrupted by user") && message.ends_with(']')
}

/// A message with `body` as its text and `kind` as its origin.
pub(super) fn message_of(body: &str, kind: &str) -> Value {
    json!({"text": body, "origin": {"kind": kind}})
}

/// What an ACP v2 permission request says besides the call it is about.
#[derive(Debug, Default)]
pub(super) struct Asked<'a> {
    pub(super) title: Option<&'a str>,
    pub(super) description: Option<&'a str>,
    /// What the card shows of it in `_meta.labby.request`.
    pub(super) about: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PartKind {
    Markdown,
    Reasoning,
    ToolCall,
    SystemNotification,
}

impl PartKind {
    const fn wire(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Reasoning => "reasoning",
            Self::ToolCall => "toolCall",
            Self::SystemNotification => "systemNotification",
        }
    }
}

#[derive(Debug)]
struct Part {
    id: String,
    kind: PartKind,
    /// The ACP v2 message it shows, by id, and the text shown of it.
    message: Option<(String, String)>,
}

/// A tool that a client lent the session.
#[derive(Debug, Clone)]
pub(super) struct Lent {
    pub(super) client_id: String,
    pub(super) name: String,
    pub(super) title: String,
}

#[derive(Debug, Default)]
struct Call {
    id: String,
    name: String,
    display_name: String,
    /// The agent gave no name, so `name` is the title.
    unnamed: bool,
    status: Option<String>,
    /// ACP's tool kind (execute, read, edit, ...).
    kind: Option<String>,
    /// The MCP server whose tool it calls, as Codex names it.
    mcp_server: Option<String>,
    mcp_tool: Option<String>,
    /// The client that lent the tool, and runs it.
    client: Option<String>,
    /// The agent has called that client's tool.
    called: bool,
    input: Option<String>,
    readied: bool,
    asked: bool,
    /// Its client can have run it with an input from before a newer question.
    ran_before: bool,
    /// How many questions about it the person was asked, whatever came of them.
    questions: u32,
    /// The host answered its question, as a client had asked for.
    by_setting: bool,
    /// The person's rule that answered it.
    approved_by: Option<Value>,
    finished: bool,
    started_at: Option<i64>,
    ended_at: Option<i64>,
    content: Vec<Value>,
    /// What describes the call in the content as the agent sent it, for a
    /// question that does not repeat it.
    told: Vec<Value>,
    /// The latest `rawOutput`, for a completion that omits it.
    raw_output: Option<Value>,
    terminal_output: Option<String>,
    terminal_id: Option<String>,
    /// How its command ended, when it did not end well.
    exit: Option<String>,
    /// Claude's adapter reports it.
    claudes: bool,
    /// The agent reported it in an update. An ACP v1 agent that reports a call
    /// only to ask about it sends a `tool_call`; one of v2 does not do that.
    streamed: bool,
    /// A subagent made it, which has no chat of its own.
    of_subagent: bool,
}

impl Call {
    fn lend(&mut self, lent: Lent) {
        self.client = Some(lent.client_id);
        self.name = lent.name;
        self.display_name = lent.title;
        self.unnamed = false;
    }

    /// A client's tool runs with the input that the person or the client was
    /// shown, so what the agent reports later is not the call's input.
    fn input_is_fixed(&self) -> bool {
        self.client.is_some() && (self.questions > 0 || self.readied || self.called)
    }
}

/// What the mapper knows about the turn it believes is open; the chat state
/// itself lives in the host.
#[derive(Debug)]
struct TurnContext {
    id: String,
    /// The id the agent's own turn had before a client's took it over.
    was: Option<String>,
    /// The chat shows it.
    shown: bool,
    /// The call that shows its plans.
    plan: String,
    started_ms: i64,
    parts: Vec<Part>,
    calls: HashMap<String, Call>,
    /// Whitespace held back so a message of only whitespace opens no part.
    waiting: Option<String>,
    /// The same for an ACP v2 message, by id.
    blank: Option<(String, String)>,
    /// The turn the agent is still running when a steer split this one off.
    origin: Option<String>,
    /// Parts the turn already had when it was resumed, so new part ids do
    /// not repeat theirs.
    offset: usize,
    /// Those were none of the agent's, only why an earlier try failed.
    blank_start: bool,
    /// The newest message, tool call or compaction in it.
    last: Option<Entity>,
    /// All of those it had, with how many came before each.
    entities: HashMap<Entity, usize>,
    /// A prompt sent from here runs it. A turn the agent started by itself has
    /// none, so no answer ever settles it.
    prompted: bool,
    /// A client started it, but its prompt has yet to go out.
    ahead: bool,
    /// The turn's plans by ACP plan id, in the order they came. An agent with
    /// one plan and no id uses the empty id.
    plans: Vec<(String, Vec<Value>)>,
    /// What its usage says so far, as AHP usage info.
    usage: Map<String, Value>,
    /// The agent reports each model call's tokens, so a total its answer
    /// carries counts nothing new.
    counted: bool,
}

/// A message of the conversation, by the agent's id for it.
#[derive(Debug)]
struct Noted {
    id: String,
    /// The turn that shows it.
    turn: String,
    user: bool,
    /// That turn showed nothing when it came.
    first: bool,
    /// It is the user's message that opened that turn, with nothing before it.
    opens: bool,
}

/// What a cursor can be next to: its anchor's kind, with every message as one,
/// and the agent's id for it.
type Entity = (&'static str, String);

/// Where in the chat a cursor is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    /// Right before all of the turn.
    Before,
    /// Somewhere in it.
    Inside,
    /// Right after all of it.
    After,
}

/// What a mapper remembers of the turns that are over.
#[derive(Debug, Default)]
pub(super) struct Past {
    /// The turn that shows each message, newest last. A message can go on over
    /// several updates.
    messages: VecDeque<Noted>,
    /// The turns that ended, each with the last entity it shows, newest last.
    ended: VecDeque<(String, Option<Entity>)>,
}

impl TurnContext {
    /// Whether it shows nothing of the agent's.
    fn is_empty(&self) -> bool {
        self.blank_start && self.parts.is_empty() && self.calls.is_empty()
    }

    fn open(id: String, started_ms: i64) -> Self {
        Self {
            plan: format!("{id}:plan"),
            id,
            was: None,
            shown: false,
            started_ms,
            parts: Vec::new(),
            calls: HashMap::new(),
            waiting: None,
            blank: None,
            origin: None,
            offset: 0,
            blank_start: true,
            last: None,
            entities: HashMap::new(),
            prompted: false,
            ahead: false,
            plans: Vec::new(),
            usage: Map::new(),
            counted: false,
        }
    }
}

/// What a turn that is resumed already shows.
#[derive(Debug, Default, Clone)]
pub(super) struct Shown {
    pub(super) parts: usize,
    /// Some of them are the agent's, not the host's word on why it failed.
    pub(super) said: bool,
    pub(super) usage: Map<String, Value>,
}

impl Shown {
    pub(super) fn of(turn: &ActiveTurn) -> Self {
        let usage = serde_json::to_value(&turn.usage).unwrap_or_default();
        Self {
            parts: turn.response_parts.len(),
            said: turn
                .response_parts
                .iter()
                .any(|part| !matches!(part, ResponsePart::Error(_))),
            usage: usage.as_object().cloned().unwrap_or_default(),
        }
    }
}

#[derive(Debug)]
struct DeferredSteer {
    turn_id: String,
    message: Value,
    pending_id: Option<String>,
}

/// Translates one chat's ACP update stream into AHP chat actions.
#[derive(Debug)]
pub(super) struct ChatMapper {
    turn: Option<TurnContext>,
    /// Set once a turn was ended here ahead of the agent, so its trailing
    /// updates do not open an orphan turn.
    silenced: bool,
    deferred_steer: Vec<DeferredSteer>,
    /// The last mapped update also carried content with no mapping.
    unmapped: bool,
    /// Replayed history: user message chunks open turns. Live, they only
    /// echo the prompt a client already sent.
    replay: bool,
    /// User text of a replayed turn not yet opened, so a message sent as
    /// several chunks stays one message.
    pending_user: Option<(String, i64)>,
    /// The agent's id for it.
    pending_id: Option<String>,
    /// The ACP v2 message it is, if it has an id.
    pending_message: Option<String>,
    /// Who sent it, as an AHP message origin.
    pending_from: &'static str,
    /// The agent's session id of a subagent's conversation. Messages from
    /// other sessions open its turns, as a user's do in a replay.
    child: Option<String>,
    /// A subagent's conversation as it happens, not as a replay tells it.
    live_child: bool,
    /// Tool calls that a turn left unfinished when it ended, newest last.
    left_calls: VecDeque<String>,
    past: Past,
    /// The turn a client stopped last, while what the agent still sends for it
    /// is dropped.
    stopped: Option<String>,
    /// The last message from another session, by its id here.
    received: Option<String>,
    /// The last message sent to another session, by its id here.
    sent: Option<String>,
    /// AHP content for the sessions the next update's tool call names, by ACP
    /// session id.
    pub(super) links: HashMap<String, Value>,
    /// The client's tool that the next update or question is about.
    pub(super) lent: Option<Lent>,
    /// Counter for ids of turns nobody announced.
    orphans: u64,
    /// Form requests of the open turn still waiting for an answer.
    open_forms: usize,
    /// The last status shown for each compaction, so an upsert that changes
    /// nothing shows nothing.
    compactions: HashMap<String, String>,
    /// Notices that came while a turn waited to start, shown once it does.
    notices: Vec<Value>,
}

/// Most notices held for a turn that waits to start.
const MAX_HELD_NOTICES: usize = 16;

fn turn_started(id: &str, started_ms: i64, message: &Value, queued: Option<&str>) -> Value {
    let mut action = json!({
        "type": "chat/turnStarted",
        "turnId": id,
        "startedAt": iso(started_ms),
        "message": message,
    });
    if let Some(queued) = queued {
        action["queuedMessageId"] = json!(queued);
    }
    action
}

impl ChatMapper {
    pub(super) fn new(replay: bool) -> Self {
        Self {
            turn: None,
            silenced: false,
            deferred_steer: Vec::new(),
            unmapped: false,
            replay,
            pending_user: None,
            pending_message: None,
            pending_from: "user",
            pending_id: None,
            child: None,
            live_child: false,
            left_calls: VecDeque::new(),
            past: Past::default(),
            stopped: None,
            received: None,
            sent: None,
            links: HashMap::new(),
            lent: None,
            orphans: 0,
            open_forms: 0,
            compactions: HashMap::new(),
            notices: Vec::new(),
        }
    }

    /// A mapper for a subagent's conversation, live or replayed.
    pub(super) fn child(id: &str, live: bool) -> Self {
        Self {
            child: Some(id.to_owned()),
            live_child: live,
            ..Self::new(true)
        }
    }

    /// Open a turn the agent starts by itself, if none is open.
    pub(super) fn open_turn(&mut self, at: i64) -> Vec<Value> {
        let mut actions = self.open_pending_user();
        self.ensure_turn(&mut actions, at);
        actions
    }

    pub(super) fn active_turn_id(&self) -> Option<&str> {
        self.turn.as_ref().map(|turn| turn.id.as_str())
    }

    /// The agent's id of the last message it sent in the turn `id`.
    pub(super) fn last_message(&self, id: &str) -> Option<&str> {
        let said = |noted: &&Noted| !noted.user && noted.turn == id;
        let noted = self.past.messages.iter().rev().find(said)?;
        Some(&noted.id)
    }

    /// The agent's ids of the messages it sent, by turn.
    pub(super) fn messages(&self) -> HashMap<String, Vec<String>> {
        let mut said = HashMap::<_, Vec<_>>::new();
        for noted in self.past.messages.iter().filter(|noted| !noted.user) {
            let turn = said.entry(noted.turn.clone()).or_default();
            turn.push(noted.id.clone());
        }
        said
    }

    /// The chat shows the turn `id`.
    pub(super) fn note_shown(&mut self, id: &str) {
        if let Some(turn) = self.turn.as_mut().filter(|turn| turn.id == id) {
            turn.shown = true;
        }
    }

    /// Whether the open turn is a client's that took over the agent's own `id`.
    pub(super) fn took_over(&self, id: &str) -> bool {
        self.turn
            .as_ref()
            .is_some_and(|turn| turn.was.as_deref() == Some(id))
    }

    /// The agent's own turn `id` could not show, because a client started `to`
    /// just before: go on in that one, whose prompt may have yet to go out.
    /// Returns the turn that shows what `id` had, if it was the agent's own.
    pub(super) fn move_open(&mut self, id: &str, to: &str, shown: Shown) -> Option<String> {
        let turn = self.turn.as_ref()?;
        if turn.was.as_deref() == Some(id) {
            return Some(turn.id.clone());
        }
        if turn.id != id || !self.take_over(to, shown) {
            return None;
        }
        self.turn.as_mut()?.ahead = true;
        Some(to.to_owned())
    }

    /// Let the client's turn `to` go on with what the agent's own open turn
    /// has, when that never showed. Returns whether the agent had such a turn.
    fn take_over(&mut self, to: &str, shown: Shown) -> bool {
        let Some(turn) = self
            .turn
            .as_mut()
            .filter(|turn| !turn.prompted && !turn.ahead && !turn.shown && turn.origin.is_none())
        else {
            return false;
        };
        let was = std::mem::replace(&mut turn.id, to.to_owned());
        turn.offset = shown.parts;
        turn.blank_start &= !shown.said;
        let own = std::mem::replace(&mut turn.usage, shown.usage);
        for (key, value) in own {
            match value {
                Value::Object(own) if key == "_meta" => usage_meta(turn).extend(own),
                value => match value.as_u64() {
                    Some(count) => add_count(&mut turn.usage, &key, count),
                    None => drop(turn.usage.insert(key, value)),
                },
            }
        }
        for noted in &mut self.past.messages {
            if noted.turn == was {
                to.clone_into(&mut noted.turn);
            }
        }
        turn.was = Some(was);
        true
    }

    /// The turn the agent knows the active one as, which a steer split
    /// leaves behind.
    pub(super) fn active_origin_id(&self) -> Option<&str> {
        self.turn
            .as_ref()
            .map(|turn| turn.origin.as_deref().unwrap_or(&turn.id))
    }

    /// The active turn's prompt, as [`Self::active_origin_id`] names it, or
    /// `None` for a turn the agent started by itself.
    pub(super) fn active_prompt_id(&self) -> Option<&str> {
        self.turn
            .as_ref()
            .filter(|turn| turn.prompted)
            .and_then(|_| self.active_origin_id())
    }

    /// Keep a notice's part for the turn that is about to start.
    pub(super) fn hold_notice(&mut self, part: Value) {
        if self.notices.len() < MAX_HELD_NOTICES {
            self.notices.push(part);
        }
    }

    /// Whether the last update mapped to actions also needs passing through,
    /// as when it opened a turn but its own content has no mapping.
    pub(super) fn take_unmapped(&mut self) -> bool {
        std::mem::take(&mut self.unmapped)
    }

    /// The actions for one update, or `None` when it has no AHP mapping and
    /// should be passed through.
    pub(super) fn map(&mut self, update: &Value, at: i64) -> Option<Vec<Value>> {
        let mapped = self.map_update(update, at);
        self.note_message(update);
        let mut actions = mapped?;
        if !self.deferred_steer.is_empty() && !(self.turn.is_some() && self.split_waits()) {
            actions.extend(self.split_held(at));
        }
        Some(actions)
    }

    /// Remember which turn shows the message an update is part of, and that it
    /// is the newest thing there.
    fn note_message(&mut self, update: &Value) {
        let user = match text(update, "sessionUpdate") {
            Some("agent_message_chunk" | "agent_thought_chunk") => false,
            // A replayed one opens its turn later, which notes it.
            Some("user_message_chunk") if !self.replay => true,
            Some("tool_call" | "tool_call_update") => {
                let turn = self.turn.as_ref();
                let id = text(update, "toolCallId")
                    .filter(|id| turn.is_some_and(|turn| turn.calls.contains_key(*id)));
                if let Some(id) = id {
                    self.note_last(("tool_call", id.to_owned()));
                }
                return;
            }
            Some("compaction_update") => {
                if let Some(id) = text(update, "compactionId") {
                    self.note_last(("compaction", id.to_owned()));
                }
                return;
            }
            _ => return,
        };
        let turn = match &self.turn {
            Some(turn) => Some(&turn.id),
            // The agent took the prompt of a turn a client has stopped since.
            None => self.stopped.as_ref().filter(|_| user && self.silenced),
        };
        let (Some(id), Some(turn)) = (text(update, "messageId"), turn.cloned()) else {
            return;
        };
        // Which prompt a user's message is of, only that prompt's answer says.
        self.remember(id, turn, user);
    }

    /// The open turn shows something new, unless it had it already.
    fn note_last(&mut self, entity: Entity) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let count = turn.entities.len();
        if !turn.entities.contains_key(&entity) && count < MAX_MESSAGES {
            turn.entities.insert(entity.clone(), count);
            turn.last = Some(entity);
        }
    }

    fn remember(&mut self, id: &str, turn: String, user: bool) {
        if self.past.messages.iter().any(|noted| noted.id == id) {
            return;
        }
        let first = match self.turn.as_ref().filter(|open| open.id == turn) {
            Some(open) => open.is_empty(),
            None => !self
                .past
                .ended
                .iter()
                .any(|(id, last)| *id == turn && last.is_some()),
        };
        if self.active_turn_id() == Some(&turn) {
            self.note_last(("message", id.to_owned()));
        }
        push(
            &mut self.past.messages,
            Noted {
                id: id.to_owned(),
                turn,
                user,
                first,
                opens: false,
            },
        );
    }

    /// The agent took the prompt of the turn `turn_id` as its message `id`,
    /// which it may have sent already or may yet send.
    pub(super) fn prompt_taken(&mut self, id: &str, turn_id: &str) {
        self.remember(id, turn_id.to_owned(), true);
        let ended = self
            .past
            .ended
            .iter_mut()
            .rev()
            .find(|(turn, _)| turn == turn_id);
        // What an ended turn shows came before a message that came later.
        let clean = ended.as_ref().is_none_or(|(_, last)| {
            last.as_ref()
                .is_none_or(|(kind, last)| *kind == "message" && last == id)
        });
        let alone = !self
            .past
            .messages
            .iter()
            .any(|noted| noted.turn == turn_id && noted.id != id && noted.user);
        if let Some((_, last)) = ended {
            last.get_or_insert_with(|| ("message", id.to_owned()));
        }
        if let Some(noted) = self.past.messages.iter_mut().find(|noted| noted.id == id) {
            let moved = noted.turn != turn_id;
            turn_id.clone_into(&mut noted.turn);
            noted.opens = noted.user && alone && if moved { clean } else { noted.first };
        }
    }

    /// The open turn, once the agent has taken its message, or when the agent
    /// opened it. One it has not heard of yet is none.
    pub(super) fn active_heard(&self) -> Option<&str> {
        let turn = self.turn.as_ref()?;
        let heard = if turn.prompted && turn.origin.is_none() {
            let mut messages = self.past.messages.iter();
            messages.any(|noted| noted.user && noted.turn == turn.id)
        } else {
            !turn.ahead
        };
        heard.then_some(&turn.id)
    }

    /// The open turn `id` goes on without what it showed so far.
    pub(super) fn start_over(&mut self, id: &str) {
        let Some(turn) = self.turn.as_mut().filter(|turn| turn.id == id) else {
            return;
        };
        let new = TurnContext::open(turn.id.clone(), turn.started_ms);
        let old = std::mem::replace(turn, new);
        turn.was = old.was;
        turn.shown = old.shown;
        turn.prompted = old.prompted;
        turn.ahead = old.ahead;
        self.open_forms = 0;
        self.leave(old.calls.into_keys());
    }

    /// The turn that shows what a cursor's anchor names, when it is one the
    /// mapper can tell, and where the cursor is in it.
    pub(super) fn place_of(&self, anchor: &Value) -> Option<(String, Side)> {
        let kind = text(anchor, "type")?;
        let position = text(anchor, "position");
        let (entity, turn, opens) = if kind == "tool_call" {
            let id = text(anchor, "toolCallId")?;
            let entity = ("tool_call", id.to_owned());
            let turn = match &self.turn {
                Some(turn) if turn.calls.contains_key(id) => &turn.id,
                _ => {
                    let mut ended = self.past.ended.iter().rev();
                    &ended.find(|(_, last)| last.as_ref() == Some(&entity))?.0
                }
            };
            (entity, turn, false)
        } else {
            let id = text(anchor, "messageId")?;
            let noted = self
                .past
                .messages
                .iter()
                .rev()
                .find(|noted| noted.id == id)?;
            (("message", id.to_owned()), &noted.turn, noted.opens)
        };
        let last = || {
            let mut ended = self.past.ended.iter().rev();
            ended.any(|(id, last)| id == turn && last.as_ref() == Some(&entity))
        };
        let side = match position {
            Some("before") if opens => Side::Before,
            Some("after") if self.active_turn_id() != Some(turn) && last() => Side::After,
            _ => Side::Inside,
        };
        Some((turn.clone(), side))
    }

    /// Where a cursor is that the agent announces now. An agent that does not
    /// tell prompts again names the last thing before one, which can be turns
    /// up: it said nothing in one that was stopped at once.
    pub(super) fn place_now(&self, anchor: &Value) -> Option<(String, Side)> {
        let (turn, side) = self.place_of(anchor)?;
        let mut since = self.past.ended.iter().rev();
        let silent = side == Side::After
            && since
                .by_ref()
                .take_while(|(id, _)| *id != turn)
                .all(|(_, last)| last.is_none());
        let new = self.turn.as_ref().filter(|new| new.entities.is_empty());
        Some(match new {
            Some(new) if silent => (new.id.clone(), Side::Before),
            _ => (turn, side),
        })
    }

    /// How far down the open turn a cursor's anchor is: the entity it names, and
    /// whether it is behind that one.
    pub(super) fn depth_of(&self, anchor: &Value) -> Option<(usize, bool)> {
        let entity = match text(anchor, "type")? {
            "tool_call" => ("tool_call", text(anchor, "toolCallId")?),
            _ => ("message", text(anchor, "messageId")?),
        };
        let at = self
            .turn
            .as_ref()?
            .entities
            .get(&(entity.0, entity.1.to_owned()))?;
        Some((*at, text(anchor, "position") == Some("after")))
    }

    /// What it remembers, for the mapper that goes on after it.
    pub(super) fn into_past(mut self) -> Past {
        drop(self.close_active("cancelled", now_ms(), None));
        self.past
    }

    /// What is left once the agent is gone: what it remembers, and the notices
    /// the next turn shows.
    pub(super) fn stopped(mut self) -> Self {
        let mut next = Self::new(false);
        next.notices = std::mem::take(&mut self.notices);
        next.follow(self.into_past());
        next
    }

    /// The chat shows the turns of `now` instead of what it showed before.
    pub(super) fn replace_past(&mut self, now: Past) {
        self.past = now;
    }

    /// Remember also what an earlier mapper of the chat did.
    pub(super) fn follow(&mut self, before: Past) {
        let now = std::mem::replace(&mut self.past, before);
        for noted in now.messages {
            push(&mut self.past.messages, noted);
        }
        for ended in now.ended {
            push(&mut self.past.ended, ended);
        }
    }

    fn map_update(&mut self, update: &Value, at: i64) -> Option<Vec<Value>> {
        let kind = text(update, "sessionUpdate")?;
        if self.silenced && self.turn.is_none() && CONTENT_KINDS.contains(&kind) {
            if let Some(id) = text(update, "toolCallId").filter(|_| !self.is_left(update)) {
                // Its updates must not bring the stopped work back later.
                self.leave([id.to_owned()]);
            }
            return Some(Vec::new());
        }
        // A plan that changes between turns is no reason to open one, which
        // would lock the chat until something ended it.
        if self.turn.is_none() && !self.replay {
            match kind {
                "plan_removed" => return Some(Vec::new()),
                "plan" | "plan_update" => return None,
                _ => {}
            }
        }
        // What a call does after its turn ended has no place in a later one,
        // and none of its updates may keep a turn open.
        if kind == "tool_call_update" && self.is_left(update) {
            return None;
        }
        if self.child.is_some() && matches!(kind, "session_message" | "session_message_chunk") {
            return self.session_message(update, at);
        }
        let mut actions = Vec::new();
        if kind != "user_message_chunk" {
            actions.extend(self.open_pending_user());
        }
        let mapped = match kind {
            "user_message_chunk" => self.user_chunk(update, at),
            "agent_message_chunk" => self.agent_chunk(PartKind::Markdown, update, at),
            "agent_thought_chunk" => self.agent_chunk(PartKind::Reasoning, update, at),
            "tool_call" | "tool_call_update" => self.tool_call(update, at),
            "plan" => self.plan("", update, at),
            // ACP's newer plan updates: an item list rewrites the plan it names
            // and a removal drops it. Markdown plans pass through.
            "plan_update" if text(field(update, "plan"), "type") == Some("items") => {
                let plan = field(update, "plan");
                self.plan(text(plan, "planId").unwrap_or_default(), plan, at)
            }
            "plan_removed" => self.remove_plan(text(update, "planId").unwrap_or_default(), at),
            "compaction_update" => self.compaction(update),
            "usage_update" => self.usage(update),
            "token_usage" => self.token_usage(update),
            "notice" => self.notice(update),
            _ => None,
        };
        match mapped {
            Some(more) => {
                actions.extend(more);
                Some(actions)
            }
            None if actions.is_empty() => None,
            // A user turn opened just now still has to reach the client, and
            // the update's own content still passes through.
            None => {
                self.unmapped = true;
                Some(actions)
            }
        }
    }

    /// A turn a client started: its own `chat/turnStarted` announced it, so
    /// only the context opens here. `shown` is what a resumed
    /// turn already shows.
    pub(super) fn begin_local(
        &mut self,
        turn_id: &str,
        started_ms: i64,
        shown: Shown,
    ) -> Vec<Value> {
        if let Some(turn) = self.turn.as_mut().filter(|turn| turn.id == turn_id) {
            // Output that came ahead of its prompt opened it already.
            turn.prompted = true;
            turn.ahead = false;
            return Vec::new();
        }
        let mut actions = Vec::new();
        // A turn of the agent's own that shows is over for the chat: this one
        // may have been stopped before the agent was ready.
        if !self.take_over(turn_id, shown.clone()) {
            if self.turn.is_some() {
                actions = self.end("cancelled", started_ms, None);
            }
            let mut turn = TurnContext::open(turn_id.to_owned(), started_ms);
            turn.offset = shown.parts;
            turn.blank_start = !shown.said;
            turn.usage = shown.usage;
            self.turn = Some(turn);
        }
        if let Some(turn) = self.turn.as_mut() {
            turn.prompted = true;
        }
        self.silenced = false;
        for part in std::mem::take(&mut self.notices) {
            actions.extend(self.system_notification(part).unwrap_or_default());
        }
        actions
    }

    /// [`Self::begin_local`] for a turn whose prompt has yet to go out, which
    /// a later one marks as sent.
    pub(super) fn begin_ahead(&mut self, turn_id: &str, at: i64, shown: Shown) -> Vec<Value> {
        let actions = self.begin_local(turn_id, at, shown);
        if let Some(turn) = self.turn.as_mut() {
            turn.prompted = false;
            turn.ahead = true;
        }
        actions
    }

    /// Whether the open turn still waits for its prompt to go out.
    pub(super) fn is_ahead(&self) -> bool {
        self.turn.as_ref().is_some_and(|turn| turn.ahead)
    }

    /// The host ended the turn itself, before its prompt went out.
    pub(super) fn forget(&mut self, turn_id: &str, at: i64) {
        if self.active_turn_id() == Some(turn_id) {
            drop(self.end("error", at, None));
        }
    }

    /// A form of the open turn was asked (`true`) or answered (`false`); a
    /// steer split waits while one is open.
    /// Answering the last one lets a held steer split run; its actions are
    /// returned.
    pub(super) fn note_form(&mut self, open: bool) -> Vec<Value> {
        if open {
            self.open_forms += 1;
            return Vec::new();
        }
        self.open_forms = self.open_forms.saturating_sub(1);
        self.flush_steer(now_ms())
    }

    /// Run a held steer split once nothing it would strand is open.
    fn flush_steer(&mut self, at: i64) -> Vec<Value> {
        if self.split_waits() {
            return Vec::new();
        }
        self.split_held(at)
    }

    /// Run every held steer split, in the order the agent took them.
    fn split_held(&mut self, at: i64) -> Vec<Value> {
        let mut actions = Vec::new();
        for deferred in std::mem::take(&mut self.deferred_steer) {
            actions.extend(self.split(deferred, at));
        }
        actions
    }

    /// A client's `chat/turnCancelled` ended the turn; closes its plan and
    /// drops what the agent still sends for it.
    pub(super) fn end_local(&mut self, turn_id: &str, at: i64) -> Vec<Value> {
        if self.active_turn_id() != Some(turn_id) {
            return Vec::new();
        }
        // A split held for an answer belonged to the cancelled prompt.
        let held = std::mem::take(&mut self.deferred_steer);
        let mut actions: Vec<Value> = self
            .end("cancelled", at, None)
            .into_iter()
            .filter(|action| action["type"] != "chat/turnCancelled")
            .collect();
        if self.child.is_some() {
            // The subagent has these messages, stopped or not.
            for message in held {
                actions.extend(self.split(message, at));
            }
        }
        self.silenced = true;
        self.stopped = Some(turn_id.to_owned());
        actions
    }

    /// The agent settled the turn a client ended, so later updates belong to
    /// whatever runs next.
    pub(super) fn unsilence(&mut self) {
        self.silenced = false;
    }

    pub(super) fn is_silenced(&self) -> bool {
        self.silenced
    }

    /// Drop what the agent sends until [`Self::unsilence`], as after a cancel.
    pub(super) fn silence(&mut self) {
        self.silenced = true;
    }

    /// Closes whatever the mapper believes is open, such as at the end of a
    /// replay or when a prompt answers.
    pub(super) fn close_active(&mut self, stop: &str, at: i64, error: Option<&str>) -> Vec<Value> {
        let mut actions = self.open_pending_user();
        // A steer the agent took while an answer was open still splits the
        // turn, so its message shows before the turn ends.
        if self.turn.is_some() {
            actions.extend(self.split_held(at));
        }
        if self.turn.is_some() {
            actions.extend(self.end(stop, at, error));
        }
        actions
    }

    /// The confirmation was answered, so later content updates may flow into
    /// the call again, and a held steer split may run; its actions are
    /// returned.
    pub(super) fn note_confirmed(&mut self, tool_call_id: &str) -> Vec<Value> {
        if let Some(call) = self
            .turn
            .as_mut()
            .and_then(|turn| turn.calls.get_mut(tool_call_id))
        {
            call.readied = true;
        }
        self.flush_steer(now_ms())
    }

    /// An approval came for a question that a newer one has replaced. A client
    /// that saw it runs its tool with the older question's input.
    pub(super) fn answered_too_late(&mut self, tool_call_id: &str) {
        let turn = self.turn.as_mut();
        if let Some(call) = turn.and_then(|turn| turn.calls.get_mut(tool_call_id)) {
            call.ran_before = true;
        }
    }

    /// A client's tool that was asked about in this turn and that the agent has
    /// not called: a chat still takes an answer when the agent took its question
    /// back.
    pub(super) fn is_uncalled(&self, turn_id: &str, tool_call_id: &str) -> bool {
        let turn = self.turn.as_ref().filter(|turn| turn.id == turn_id);
        turn.and_then(|turn| turn.calls.get(tool_call_id))
            .is_some_and(|call| call.client.is_some() && !call.called && !call.finished)
    }

    /// Whether the call is of a client's tool, and the agent has not called it.
    pub(super) fn is_uncalled_tool(&self, tool_call_id: &str) -> bool {
        let turn = self.turn.as_ref();
        turn.and_then(|turn| turn.calls.get(tool_call_id))
            .is_some_and(|call| call.client.is_some() && !call.called)
    }

    /// Whether a new question about the call is for the input it has. One that
    /// tells none is.
    pub(super) fn asks_the_same(&self, tool_call_id: &str, asked: &Value) -> bool {
        let turn = self.turn.as_ref();
        turn.and_then(|turn| turn.calls.get(tool_call_id))
            .is_some_and(|call| {
                let input = told_input(call, asked);
                input.is_none() || has_input(call, input.as_deref())
            })
    }

    /// What a question about a known call says, with what the agent told of the
    /// call before: it need not say that again.
    pub(super) fn described(&self, tool_call_id: &str, asked: &Value) -> Value {
        let mut described = asked.clone();
        let turn = self.turn.as_ref();
        let Some(call) = turn.and_then(|turn| turn.calls.get(tool_call_id)) else {
            return described;
        };
        let mut fill = |key: &str, value: Option<Value>| {
            if field(asked, key).is_null()
                && let Some(value) = value
            {
                described[key] = value;
            }
        };
        fill("title", Some(json!(call.display_name)));
        fill("kind", call.kind.as_ref().map(|kind| json!(kind)));
        fill("name", (!call.unnamed).then(|| json!(call.name)));
        let input = call.input.as_deref();
        fill(
            "rawInput",
            input.and_then(|raw| serde_json::from_str(raw).ok()),
        );
        fill("content", Some(json!(call.told)));
        described
    }

    /// The MCP server that Codex asks about in an approval of one of its tools,
    /// by the name Codex has for it. Only for a call that the turn shows and
    /// that nobody has answered yet: anything else can be a server's own
    /// question, made to look like Codex's.
    pub(super) fn approval_server(&self, params: &Value) -> Option<&str> {
        if field(field(params, "_meta"), "is_mcp_tool_approval") != true {
            return None;
        }
        let id = text(field(params, "toolCall"), "toolCallId")?;
        let call = self.turn.as_ref()?.calls.get(id)?;
        let open = !call.finished && !call.asked && !call.by_setting;
        call.mcp_server.as_deref().filter(|_| open)
    }

    /// The MCP tool a call of the turn runs, if Codex named one.
    pub(super) fn mcp_tool(&self, call: &str) -> Option<&str> {
        self.turn.as_ref()?.calls.get(call)?.mcp_tool.as_deref()
    }

    /// Whether the agent streamed the call as one of this conversation itself.
    pub(super) fn is_own(&self, tool_call_id: &str) -> bool {
        let turn = self.turn.as_ref();
        turn.and_then(|turn| turn.calls.get(tool_call_id))
            .is_some_and(|call| !call.of_subagent && call.streamed)
    }

    /// Whether the turn has no such call yet, or one that nobody was asked about
    /// and that no client runs.
    pub(super) fn is_unasked(&self, tool_call_id: &str) -> bool {
        let turn = self.turn.as_ref();
        turn.and_then(|turn| turn.calls.get(tool_call_id))
            .is_none_or(|call| {
                !call.asked && !call.by_setting && !call.finished && call.client.is_none()
            })
    }

    /// A rule of the person answered the question about the call, for the input
    /// the question has. `by` is what the chat shows of the rule.
    pub(super) fn approved_by_rule(&mut self, tool_call: &Value, by: Value) -> Vec<Value> {
        if let Some(turn) = self.turn.as_mut()
            && let Some(call) = text(tool_call, "toolCallId").and_then(|id| turn.calls.get_mut(id))
        {
            call.input = told_input(call, tool_call).or(call.input.take());
        }
        let mut actions = self.approved_by_setting(tool_call);
        if let Some(turn) = self.turn.as_mut()
            && let Some(call) = text(tool_call, "toolCallId").and_then(|id| turn.calls.get_mut(id))
        {
            call.approved_by = Some(by);
            // With its name in it.
            actions.pop();
            actions.push(tool_ready(&turn.id, call));
        }
        actions
    }

    /// The host approved the call because a client had asked for that, so it
    /// runs without a question.
    pub(super) fn approved_by_setting(&mut self, tool_call: &Value) -> Vec<Value> {
        let mut actions = Vec::new();
        let Some(turn) = self.turn.as_mut() else {
            return actions;
        };
        let turn_id = turn.id.clone();
        let known = text(tool_call, "toolCallId").is_some_and(|id| turn.calls.contains_key(id));
        let call = call_of(turn, tool_call);
        if !known {
            call.started_at = Some(now_ms());
            call.input = tool_call.get("rawInput").map(Value::to_string);
            actions.push(tool_start(&turn_id, call));
        }
        call.by_setting = true;
        actions.push(tool_ready(&turn_id, call));
        actions
    }

    /// The agent called a client's tool, in the tool call it reported as `id`. A
    /// call without an id is the one it reported for that tool and has not made
    /// yet, if any: that one can run already, as approved. Returns the call's id
    /// and the actions that have the client run it, or why it may not run.
    pub(super) fn client_call(
        &mut self,
        id: Option<&str>,
        lent: Lent,
        input: Option<String>,
        at: i64,
    ) -> Result<(String, Vec<Value>), &'static str> {
        let turn = self
            .turn
            .as_mut()
            .ok_or("the turn was stopped before the tool could run")?;
        let turn_id = turn.id.clone();
        let is_for =
            |call: &Call| call.client.as_ref() == Some(&lent.client_id) && call.name == lent.name;
        let waits = |call: &Call| call.asked && !call.readied;
        let reported = match id {
            Some(id) => turn.calls.get(id),
            None => {
                let calls = turn.calls.values();
                let open = calls.filter(|call| is_for(call) && !call.called && !call.finished);
                // The one with this input, if the agent reported more.
                open.min_by_key(|call| {
                    let fit = if has_input(call, input.as_deref()) {
                        0
                    } else if call.input.is_none() && !call.input_is_fixed() {
                        // The agent has yet to tell its input.
                        1
                    } else {
                        2
                    };
                    (fit, waits(call), call.started_at)
                })
            }
        };
        if reported.is_some_and(|call| call.client.is_some() && !is_for(call)) {
            return Err("this tool call was reported for another tool, so it does not run");
        }
        if reported.is_some_and(waits) {
            return Err("the person has not answered yet whether this tool may run");
        }
        let own = reported.is_none_or(|call| call.client.is_some() && !call.called);
        // The person's answer, and what the client runs, is for that input.
        if own
            && reported.is_some_and(|call| {
                call.input_is_fixed() && (call.ran_before || !has_input(call, input.as_deref()))
            })
        {
            return Err("the person was asked about this tool with another input");
        }
        let id = reported
            .map(|call| call.id.clone())
            .or(id.map(str::to_owned));
        // A contributor cannot be added to a call that shows already.
        let id = id
            .filter(|_| own)
            .unwrap_or_else(|| format!("client-tool-{}", uuid::Uuid::new_v4()));
        let mut actions = Vec::new();
        let known = turn.calls.contains_key(&id);
        let call = call_of(turn, &json!({"toolCallId": id}));
        if !known {
            call.lend(lent);
            call.started_at = Some(at);
            actions.push(tool_start(&turn_id, call));
        }
        call.called = true;
        call.status = Some("in_progress".to_owned());
        if input.is_some() {
            call.input = input;
        }
        // Once approved, it runs already.
        if !call.readied && !call.finished {
            actions.push(tool_ready(&turn_id, call));
        }
        Ok((id, actions))
    }

    /// The chat has the final result of a client's tool.
    pub(super) fn client_call_over(&mut self, id: &str) {
        if let Some(call) = self.turn.as_mut().and_then(|turn| turn.calls.get_mut(id)) {
            call.finished = true;
        }
    }

    /// The agent gave up on a client's tool.
    pub(super) fn client_call_dropped(&mut self, id: &str) -> Option<Value> {
        let turn = self.turn.as_mut()?;
        let call = turn.calls.get_mut(id).filter(|call| !call.finished)?;
        call.status = Some("failed".to_owned());
        call.content =
            vec![json!({"type": "text", "text": "The agent stopped waiting for this tool"})];
        Some(tool_complete(&turn.id, call, None))
    }

    /// Puts the call in pending confirmation with the agent's options, starting
    /// it first if no update named it yet. Also returns the question's number
    /// among those about the call.
    pub(super) fn confirmation_ready(
        &mut self,
        tool_call: &Value,
        options: &[Value],
        asked: Asked<'_>,
    ) -> Option<(u32, Vec<Value>)> {
        let lent = self.lent.take();
        let tool_call_id = text(tool_call, "toolCallId")?;
        let turn = self.turn.as_mut()?;
        let mut actions = Vec::new();
        let turn_id = turn.id.clone();
        let known = turn.calls.contains_key(tool_call_id);
        let call = call_of(turn, tool_call);
        if !known && let Some(lent) = lent {
            call.lend(lent);
        }
        if !known {
            call.status = Some("pending".to_owned());
            call.started_at = Some(now_ms());
            actions.push(tool_start(&turn_id, call));
        }
        // The request's arguments are the ones the client approves. Those of a
        // client's tool that can run already stay, and are the ones shown.
        let runs = call.client.is_some() && (call.readied || call.called);
        if !runs && let Some(input) = told_input(call, tool_call) {
            call.input = Some(input);
        }
        if let Some(content) = proposed::content_of(tool_call) {
            call.told.clone_from(content);
        }
        call.asked = true;
        call.questions += 1;
        let question = call.questions;
        call.by_setting = false;
        call.approved_by = None;
        // A fresh confirmation waits on its own answer.
        call.readied = false;
        let described = asked.description.filter(|more| !more.trim().is_empty());
        let mut invocation = call.display_name.clone();
        let shown = [call.display_name.as_str(), described.unwrap_or_default()];
        let mut texts = proposed::texts(&call.told, &shown, parsed_input(call).as_ref());
        texts.extend(proposed::left_out(&call.told));
        for more in described
            .into_iter()
            .chain(texts.iter().map(String::as_str))
        {
            invocation.push_str("\n\n");
            invocation.push_str(more);
        }
        let mut ready = json!({
            "type": "chat/toolCallReady",
            "turnId": turn_id,
            "toolCallId": tool_call_id,
            "invocationMessage": invocation,
        });
        // Without a title of its own a client can take the message for one.
        let own = (!texts.is_empty()).then_some(call.display_name.as_str());
        let title = asked.title.or_else(|| text(tool_call, "title")).or(own);
        if let Some(title) = title {
            ready["confirmationTitle"] = json!(title);
        }
        if let Some(input) = &call.input {
            ready["toolInput"] = json!(input);
        }
        extend(&mut ready, intention_of(call));
        let edits = proposed::edits(&call.told);
        if !edits.is_empty() {
            ready["edits"] = json!({"items": edits});
        }
        let shown = prompt::confirmation_options(question, options);
        if !shown.is_empty() {
            ready["options"] = Value::Array(shown);
        }
        extend(&mut ready, call_meta(call));
        prompt::mark_needs_option(&mut ready, question, options);
        if asked
            .about
            .as_object()
            .is_some_and(|about| !about.is_empty())
        {
            ready["_meta"]["labby"]["request"] = asked.about;
        }
        actions.push(ready);
        Some((question, actions))
    }

    /// The agent withdrew its question about a call, so it goes on without a
    /// client's answer.
    pub(super) fn withdrawn(&mut self, tool_call_id: &str) -> Vec<Value> {
        let mut actions = Vec::new();
        if let Some(turn) = self.turn.as_mut()
            && let Some(call) = turn.calls.get_mut(tool_call_id)
            && !call.finished
        {
            call.asked = false;
            // A client runs its tool as soon as it sees the call as ready, so
            // that waits for the agent's call.
            if call.client.is_none() || call.called {
                actions.push(tool_ready(&turn.id, call));
            }
        }
        actions.extend(self.flush_steer(now_ms()));
        actions
    }

    /// AHP has no place for a message inside a turn, so a steer completes the
    /// running turn and opens one carrying it, as VS Code's own host does;
    /// `pending_id` is the steering message the new turn consumes.
    pub(super) fn steer(
        &mut self,
        turn_id: &str,
        at: i64,
        message: &Value,
        pending_id: Option<&str>,
    ) -> Vec<Value> {
        let deferred = DeferredSteer {
            turn_id: turn_id.to_owned(),
            message: message.clone(),
            pending_id: pending_id.map(str::to_owned),
        };
        // The split waits for whatever it would strand, and for any split
        // already held, so they run in order.
        if self.split_waits() || !self.deferred_steer.is_empty() {
            self.deferred_steer.push(deferred);
            return Vec::new();
        }
        self.split(deferred, at)
    }

    fn split(&mut self, deferred: DeferredSteer, at: i64) -> Vec<Value> {
        let DeferredSteer {
            turn_id,
            message,
            pending_id,
        } = deferred;
        let origin = self
            .turn
            .as_ref()
            .map(|turn| turn.origin.clone().unwrap_or_else(|| turn.id.clone()));
        let prompted = self.active_prompt_id().is_some();
        let counted = self.is_counted();
        let mut actions = if self.turn.is_some() {
            let mut ended = self.end("end_turn", at, None);
            // The agent is still on its prompt, so the host must not start a
            // queued turn now.
            if let Some(complete) = ended.last_mut() {
                complete["_meta"] = json!({"labby": {"steered": true}});
            }
            ended
        } else {
            Vec::new()
        };
        actions.extend(self.start(&turn_id, at, &message, pending_id.as_deref()));
        if origin.is_some() {
            if let Some(turn) = self.turn.as_mut() {
                turn.origin = origin;
                turn.prompted = prompted;
                turn.counted = counted;
            }
            return actions;
        }
        actions.extend(self.end("end_turn", at, None));
        actions
    }

    /// Whether ending the turn now would strand something in it: an open
    /// question, or a tool call still running, whose later updates must
    /// land on the call they belong to.
    pub(super) fn split_waits(&self) -> bool {
        self.turn.as_ref().is_some_and(|turn| {
            self.open_forms > 0
                || turn
                    .calls
                    .iter()
                    .any(|(id, call)| *id != turn.plan && !call.finished)
        })
    }

    fn start(
        &mut self,
        id: &str,
        started_ms: i64,
        message: &Value,
        queued: Option<&str>,
    ) -> Vec<Value> {
        self.silenced = false;
        // A replayed exchange ends where the next one begins; live, a new
        // turn replaces one the agent never finished.
        let stop = if self.replay { "end_turn" } else { "cancelled" };
        let mut actions = if self.turn.is_some() {
            self.end(stop, started_ms, None)
        } else {
            Vec::new()
        };
        actions.extend(self.split_held(started_ms));
        self.turn = Some(TurnContext::open(id.to_owned(), started_ms));
        actions.push(turn_started(id, started_ms, message, queued));
        actions
    }

    /// Content that arrives with no turn open belongs to a turn nobody
    /// announced, such as a replay cut mid-turn.
    fn ensure_turn(&mut self, actions: &mut Vec<Value>, at: i64) {
        if self.turn.is_none() {
            self.orphans += 1;
            let id = format!("orphan-{at}-{}", self.orphans);
            actions.extend(self.start(&id, at, &message_of("", "agent"), None));
        }
    }

    /// Opens the replayed user turn whose text was held, if any.
    pub(super) fn open_pending_user(&mut self) -> Vec<Value> {
        let Some((body, at)) = self.pending_user.take() else {
            return Vec::new();
        };
        self.orphans += 1;
        let id = format!("user-{at}-{}", self.orphans);
        let noted = self.pending_id.take();
        let own = crate::side_chat::without_context(&body);
        let (own, attached) = crate::side_chat::without_attached(own);
        let own = crate::remembered::without_block(own);
        let mut message = message_of(&own, self.pending_from);
        if !attached.is_empty() {
            message["attachments"] = json!(attached);
        }
        if self.live_child && (self.split_waits() || !self.deferred_steer.is_empty()) {
            // Ending the turn now would strand its question or its tool.
            self.deferred_steer.push(DeferredSteer {
                turn_id: id.clone(),
                message,
                pending_id: None,
            });
            if let Some(noted) = noted {
                self.remember(&noted, id, true);
            }
            return Vec::new();
        }
        let actions = self.start(&id, at, &message, None);
        if let Some(noted) = noted {
            self.prompt_taken(&noted, &id);
        }
        actions
    }

    fn user_chunk(&mut self, update: &Value, at: i64) -> Option<Vec<Value>> {
        if !self.replay {
            // Live, the adapter echoes the prompt a client already sent.
            return None;
        }
        let mark = field(update, MARK);
        let message = text(mark, "message");
        let mut actions = Vec::new();
        // An ACP v2 message is whole by its id, so the next one opens a turn
        // of its own even with no answer between them.
        if message.is_some() && message != self.pending_message.as_deref() {
            actions = self.open_pending_user();
            self.pending_message = message.map(str::to_owned);
        }
        // So does another message of an agent that names its messages.
        let id = text(update, "messageId");
        if id.is_some() && self.pending_id.is_some() && id != self.pending_id.as_deref() {
            actions.extend(self.open_pending_user());
        }
        let Some(body) = text(field(update, "content"), "text") else {
            // An attachment passes through, but still marks where the user
            // spoke, so the answer after it opens a turn of its own.
            if self.pending_user.is_none() {
                self.pending_id = text(update, "messageId").map(str::to_owned);
                self.pending_user = Some((String::new(), at));
                self.pending_from = "user";
            }
            if actions.is_empty() {
                return None;
            }
            self.unmapped = true;
            return Some(actions);
        };
        if is_interruption(body) {
            actions.extend(self.close_active("cancelled", at, None));
            return Some(actions);
        }
        match &mut self.pending_user {
            Some((held, _)) if mark["replace"] == true => body.clone_into(held),
            Some((held, _)) => held.push_str(body),
            None => {
                self.pending_user = Some((body.to_owned(), at));
                self.pending_id = text(update, "messageId").map(str::to_owned);
                self.pending_from = "user";
            }
        }
        Some(actions)
    }

    /// A message between sessions, whole or as one more chunk. One the
    /// subagent received opens its next turn; one it sent passes through.
    fn session_message(&mut self, update: &Value, at: i64) -> Option<Vec<Value>> {
        let id = text(update, "messageId")?;
        let own = self.child.as_deref();
        let recipient = text(update, "recipientSessionId");
        if text(update, "senderSessionId").is_some_and(|sender| Some(sender) == own)
            || recipient.is_some_and(|recipient| Some(recipient) != own)
        {
            self.sent = Some(id.to_owned());
        }
        if self.sent.as_deref() == Some(id) {
            return None;
        }
        let whole = text(update, "sessionUpdate") == Some("session_message");
        let content = field(update, "content");
        let blocks = match content {
            Value::Array(blocks) => blocks.as_slice(),
            Value::Object(_) => std::slice::from_ref(content),
            _ => &[],
        };
        let body: String = blocks
            .iter()
            .filter_map(|block| text(block, "text"))
            .collect();
        self.unmapped |= blocks.iter().any(|block| text(block, "text").is_none());
        if self.received.as_deref() == Some(id) {
            // Once the subagent has answered it, a change to it passes through.
            let (held, _) = self.pending_user.as_mut()?;
            if !whole {
                held.push_str(&body);
            } else if update.get("content").is_some() {
                *held = body;
            }
            return Some(Vec::new());
        }
        let actions = self.open_pending_user();
        self.received = Some(id.to_owned());
        self.pending_user = Some((body, at));
        self.pending_id = Some(id.to_owned());
        self.pending_from = "agent";
        self.silenced = false;
        Some(actions)
    }

    fn agent_chunk(&mut self, kind: PartKind, update: &Value, at: i64) -> Option<Vec<Value>> {
        let content = field(update, "content");
        if text(content, "type") != Some("text") {
            return None;
        }
        let written = text(content, "text")?;
        let mark = field(update, MARK);
        if let Some(message) = text(mark, "message") {
            let whole = mark["replace"] == true;
            return self.message_text(kind, message, written, whole, at);
        }
        let mut actions = Vec::new();
        self.ensure_turn(&mut actions, at);
        let turn = self.turn.as_mut()?;
        let held = turn.waiting.take();
        let mut body = written.to_owned();
        let last_kind = turn.parts.last().map(|part| part.kind);
        if kind == PartKind::Markdown && last_kind != Some(PartKind::Markdown) {
            body = format!("{}{written}", held.as_deref().unwrap_or_default());
            if body.trim().is_empty() {
                turn.waiting = Some(body);
                return Some(actions);
            }
        }
        let reuse = held.is_none() && last_kind == Some(kind);
        if !reuse {
            let id = format!("{}:{}", turn.id, turn.offset + turn.parts.len());
            actions.push(json!({
                "type": "chat/responsePart",
                "turnId": turn.id,
                "part": {"kind": kind.wire(), "id": id, "content": ""},
            }));
            turn.parts.push(Part {
                id,
                kind,
                message: None,
            });
        }
        let part_id = turn.parts.last().map(|part| part.id.clone())?;
        actions.push(text_delta(&turn.id, &part_id, kind, &body));
        Some(actions)
    }

    /// Text of an ACP v2 message, which goes on in the part that shows the
    /// message wherever that is in the turn. AHP can only add to a part, so
    /// `whole` text adds what is new in it, or shows again when it differs.
    fn message_text(
        &mut self,
        kind: PartKind,
        message: &str,
        written: &str,
        whole: bool,
        at: i64,
    ) -> Option<Vec<Value>> {
        let mut actions = Vec::new();
        self.ensure_turn(&mut actions, at);
        let turn = self.turn.as_mut()?;
        let shown = turn.parts.iter_mut().rev().find(|part| {
            part.kind == kind && part.message.as_ref().is_some_and(|(id, _)| id == message)
        });
        if let Some((id, (_, shown))) =
            shown.and_then(|part| Some((part.id.clone(), part.message.as_mut()?)))
        {
            let more = if !whole {
                Some(written)
            } else if written.trim() == shown.trim() {
                Some("")
            } else {
                written.strip_prefix(shown.as_str())
            };
            if let Some(more) = more {
                if !more.is_empty() {
                    shown.push_str(more);
                    actions.push(text_delta(&turn.id, &id, kind, more));
                }
                return Some(actions);
            }
        }
        let held = turn.blank.take().filter(|(id, _)| !whole && id == message);
        let body = held.map_or_else(|| written.to_owned(), |(_, held)| held + written);
        if body.trim().is_empty() {
            turn.blank = Some((message.to_owned(), body));
            return Some(actions);
        }
        let id = format!("{}:{}", turn.id, turn.offset + turn.parts.len());
        actions.push(json!({
            "type": "chat/responsePart",
            "turnId": turn.id,
            "part": {"kind": kind.wire(), "id": id, "content": ""},
        }));
        actions.push(text_delta(&turn.id, &id, kind, &body));
        turn.parts.push(Part {
            id,
            kind,
            message: Some((message.to_owned(), body)),
        });
        Some(actions)
    }

    fn tool_call(&mut self, update: &Value, at: i64) -> Option<Vec<Value>> {
        let tool_call_id = text(update, "toolCallId")?.to_owned();
        let mut actions = Vec::new();
        self.ensure_turn(&mut actions, at);
        let lent = self.lent.take();
        let turn = self.turn.as_mut()?;
        let known = turn.calls.contains_key(&tool_call_id);
        let turn_id = turn.id.clone();
        let call = call_of(turn, update);
        if !known && let Some(lent) = lent {
            call.lend(lent);
        }
        if call.finished {
            return Some(actions);
        }
        if let Some(status) = text(update, "status") {
            call.status = Some(status.to_owned());
        } else if !known {
            call.status = Some("pending".to_owned());
        }
        call.started_at.get_or_insert(at);
        if !known {
            actions.push(tool_start(&turn_id, call));
        }
        let arrived = told_input(call, update).filter(|_| !call.input_is_fixed());
        if let Some(input) = &arrived {
            call.input = Some(input.clone());
        }
        if field(field(update, "_meta"), "is_mcp_tool_call") == true
            && let Some(server) = text(field(update, "rawInput"), "server")
        {
            let named = text(field(update, "_meta"), SERVER_NAME);
            call.mcp_server = Some(named.unwrap_or(server).to_owned());
            call.mcp_tool = text(field(update, "rawInput"), "tool").map(str::to_owned);
        }
        // A content list, even an empty one, replaces the call's content.
        let mut blocks = content_blocks(update);
        for named in sessions_named(update) {
            match self.links.get(named) {
                Some(link) => blocks.push(link.clone()),
                // One this host does not know, such as one from old history.
                None => self.unmapped = true,
            }
        }
        if let Some(content) = proposed::content_of(update) {
            // But a chat's origin names its call for good, so the link stays.
            let adds = field(update, MARK)["adds"] == true;
            if !adds {
                call.told.clear();
            }
            let runs = call.readied || call.status.as_deref() != Some("pending");
            call.told.extend(proposed::describing(content, runs));
            let mut kept = std::mem::take(&mut call.content);
            kept.retain(|block| adds || text(block, "type") == Some("subagent"));
            kept.retain(|link| {
                let chat = link.get("resource");
                chat.is_none() || blocks.iter().all(|block| block.get("resource") != chat)
            });
            call.content = blocks.clone();
            call.content.append(&mut kept);
        }
        let meta = field(update, "_meta");
        let terminal_block = field(update, "content").as_array().and_then(|blocks| {
            blocks
                .iter()
                .find(|block| text(block, "type") == Some("terminal"))
        });
        call.terminal_id = terminal_block
            .and_then(|block| text(block, "terminalId"))
            .or_else(|| text(field(meta, "terminal_info"), "terminal_id"))
            .map(str::to_owned)
            .or_else(|| call.terminal_id.clone());
        let output = field(meta, "terminal_output");
        let own_terminal = call.terminal_id.as_deref().unwrap_or(&call.id);
        let chunk = (text(output, "terminal_id") == Some(own_terminal))
            .then(|| text(output, "data"))
            .flatten()
            .filter(|chunk| !chunk.is_empty());
        if let Some(chunk) = chunk {
            let previous = call.terminal_output.take().unwrap_or_default();
            let room = (MAX_OUTPUT_CHARS + 1).saturating_sub(previous.chars().count());
            call.terminal_output = Some(previous + &chunk.chars().take(room).collect::<String>());
        }
        let exit = field(meta, "terminal_exit");
        let exit = (text(exit, "terminal_id") == Some(own_terminal)).then(|| {
            let code = field(exit, "exit_code").as_i64();
            exit_note(text(exit, "signal"), code)
        });
        call.streamed |= text(update, "sessionUpdate") == Some("tool_call_update");
        call.claudes |= meta.get("claudeCode").is_some();
        call.of_subagent |= !field(field(meta, "claudeCode"), "parentToolUseId").is_null();
        let exited = exit.as_ref().is_some_and(|exit| call.exit != *exit);
        call.exit = exit.unwrap_or_else(|| call.exit.take());
        if let Some(raw) = update.get("rawOutput").filter(|raw| !raw.is_null()) {
            call.raw_output = Some(raw.clone());
        }
        let terminal = matches!(call.status.as_deref(), Some("completed" | "failed"));
        let readied = may_ready(call) && (!call.readied || arrived.is_some());
        if readied {
            actions.push(tool_ready(&turn_id, call));
        }
        if terminal && call.client.is_some() && !call.readied && !call.asked {
            // It ended without a call, and what a client sees running it runs.
            let mut ready = tool_ready(&turn_id, call);
            if let Some(fields) = ready.as_object_mut() {
                fields.remove("confirmed");
            }
            actions.push(ready);
        }
        if terminal {
            call.ended_at = Some(at);
            let raw = call.raw_output.clone();
            actions.push(tool_complete(&turn_id, call, raw.as_ref()));
        } else if call.readied
            && call.client.is_none()
            && !call_content(call, None).is_empty()
            && (!blocks.is_empty() || chunk.is_some() || exited || readied)
        {
            actions.push(tool_content(&turn_id, call));
        }
        Some(actions)
    }

    /// One synthetic call holds the turn's plans, rewritten by every plan
    /// update and completed when the turn ends.
    fn plan(&mut self, plan: &str, update: &Value, at: i64) -> Option<Vec<Value>> {
        let mut actions = Vec::new();
        self.ensure_turn(&mut actions, at);
        let entries = field(update, "entries")
            .as_array()
            .cloned()
            .unwrap_or_default();
        let plans = &mut self.turn.as_mut()?.plans;
        match plans.iter_mut().find(|(id, _)| id == plan) {
            Some((_, held)) => *held = entries,
            None => plans.push((plan.to_owned(), entries)),
        }
        actions.extend(self.show_plans(at)?);
        Some(actions)
    }

    /// The agent dropped a plan; one this turn never showed changes nothing.
    fn remove_plan(&mut self, plan: &str, at: i64) -> Option<Vec<Value>> {
        let Some(turn) = self.turn.as_mut() else {
            return Some(Vec::new());
        };
        let before = turn.plans.len();
        turn.plans.retain(|(id, _)| id != plan);
        if turn.plans.len() == before {
            return Some(Vec::new());
        }
        self.show_plans(at)
    }

    fn show_plans(&mut self, at: i64) -> Option<Vec<Value>> {
        let mut actions = Vec::new();
        let turn = self.turn.as_mut()?;
        let id = turn.plan.clone();
        let first = !turn.calls.contains_key(&id);
        let turn_id = turn.id.clone();
        let entries: Vec<Value> = turn
            .plans
            .iter()
            .flat_map(|(_, entries)| entries.clone())
            .collect();
        let call = call_of(
            turn,
            &json!({"toolCallId": id, "title": "Plan", "name": "plan"}),
        );
        if first {
            call.started_at = Some(at);
            actions.push(tool_start(&turn_id, call));
            call.status = Some("in_progress".to_owned());
        }
        let mut ready = tool_ready(&turn_id, call);
        let mut lines = vec!["**Plan**".to_owned(), String::new()];
        lines.extend(entries.iter().map(|entry| entry_line(entry, true)));
        ready["invocationMessage"] = json!({"markdown": lines.join("\n")});
        actions.push(ready);
        call.content = entries
            .iter()
            .map(|entry| json!({"type": "text", "text": entry_line(entry, false)}))
            .collect();
        actions.push(tool_content(&turn_id, call));
        Some(actions)
    }

    /// An ACP notice during a turn becomes a system notification in it. The
    /// caller shows one that comes between turns.
    fn notice(&mut self, update: &Value) -> Option<Vec<Value>> {
        self.system_notification(notice_part(update)?)
    }

    /// A compaction shows as a system notification each time its status
    /// changes, with the update under `_meta.acp.compaction`.
    fn compaction(&mut self, update: &Value) -> Option<Vec<Value>> {
        self.turn.as_ref()?;
        let id = text(update, "compactionId")?.to_owned();
        // ACP v2 leaves out a status that has not changed.
        let status = text(update, "status")
            .or_else(|| self.compactions.get(&id).map(String::as_str))
            .unwrap_or("in_progress")
            .to_owned();
        if self.compactions.get(&id) == Some(&status) {
            return Some(Vec::new());
        }
        if self.compactions.len() >= MAX_COMPACTIONS && !self.compactions.contains_key(&id) {
            self.compactions.clear();
        }
        self.compactions.insert(id, status.clone());
        let content = match status.as_str() {
            "in_progress" => "Compacting the conversation".to_owned(),
            "completed" => "Compacted the conversation".to_owned(),
            "cancelled" => "Compaction cancelled".to_owned(),
            "failed" => match text(update, "error") {
                Some(error) => format!("Compaction failed: {error}"),
                None => "Compaction failed".to_owned(),
            },
            other => format!("Compaction {other}"),
        };
        self.system_notification(notification_part(&content, &json!({"compaction": update})))
    }

    fn system_notification(&mut self, part: Value) -> Option<Vec<Value>> {
        let turn = self.turn.as_mut()?;
        turn.waiting = None;
        let id = format!("{}:{}", turn.id, turn.offset + turn.parts.len());
        turn.parts.push(Part {
            id,
            kind: PartKind::SystemNotification,
            message: None,
        });
        Some(vec![json!({
            "type": "chat/responsePart",
            "turnId": turn.id,
            "part": part,
        })])
    }

    /// Calls no later turn may show.
    fn leave(&mut self, calls: impl IntoIterator<Item = String>) {
        self.left_calls.extend(calls);
        let over = self.left_calls.len().saturating_sub(MAX_LEFT_CALLS);
        self.left_calls.drain(..over);
    }

    /// Whether an update is about a call an earlier turn left unfinished.
    fn is_left(&self, update: &Value) -> bool {
        text(update, "toolCallId").is_some_and(|id| {
            self.left_calls.iter().any(|left| left == id)
                && self
                    .turn
                    .as_ref()
                    .is_none_or(|turn| !turn.calls.contains_key(id))
        })
    }

    /// Whether an update opens a turn when none is open.
    pub(super) fn opens_turn(&self, update: &Value) -> bool {
        self.turn.is_none()
            && !self.silenced
            && match text(update, "sessionUpdate") {
                Some("agent_message_chunk" | "agent_thought_chunk" | "tool_call") => true,
                Some("tool_call_update") => !self.is_left(update),
                _ => false,
            }
    }

    /// Whether a call with this id can still show a link: it is not over, and
    /// nothing hides what the agent sends.
    pub(super) fn takes_link(&self, id: &str) -> bool {
        match &self.turn {
            Some(turn) if turn.calls.contains_key(id) => !turn.calls[id].finished,
            turn => (turn.is_some() || !self.silenced) && !self.left_calls.iter().any(|l| l == id),
        }
    }

    /// Whether the open turn shows this tool call.
    pub(super) fn has_call(&self, id: &str) -> bool {
        let turn = self.turn.as_ref();
        turn.is_some_and(|turn| turn.calls.contains_key(id))
    }

    /// Whether the agent reports the open turn's tokens call by call.
    pub(super) fn is_counted(&self) -> bool {
        self.turn.as_ref().is_some_and(|turn| turn.counted)
    }

    /// The context window and the session's totals, on the open turn. Between
    /// turns they pass through.
    fn usage(&mut self, update: &Value) -> Option<Vec<Value>> {
        let turn = self.turn.as_mut()?;
        let meta = usage_meta(turn);
        meta.insert(
            "context".to_owned(),
            json!({"used": field(update, "used"), "size": field(update, "size")}),
        );
        let cost = field(update, "cost");
        if cost.get("amount").is_some_and(Value::is_number) {
            meta.insert(
                "cost".to_owned(),
                json!({"amount": cost["amount"], "currency": field(cost, "currency")}),
            );
        }
        match update.get("cumulativeUsage") {
            None => {}
            Some(Value::Null) => {
                meta.remove("cumulativeUsage");
            }
            Some(total) => {
                meta.insert("cumulativeUsage".to_owned(), total.clone());
            }
        }
        Some(vec![usage_action(turn)])
    }

    /// The tokens of one more model call, added to the turn's. Between turns
    /// they have no place, and pass through.
    fn token_usage(&mut self, update: &Value) -> Option<Vec<Value>> {
        let turn = self.turn.as_mut()?;
        let tokens = field(update, "usage").as_object()?;
        turn.counted = true;
        for (from, to) in TOKEN_COUNTS {
            if let Some(count) = tokens.get(from).and_then(Value::as_u64) {
                add_count(&mut turn.usage, to, count);
            }
        }
        let model = text(update, "model");
        if let Some(model) = model {
            turn.usage.insert("model".to_owned(), json!(model));
        }
        add_by_model(usage_meta(turn), model, tokens);
        Some(vec![usage_action(turn)])
    }

    fn end(&mut self, stop: &str, at: i64, error: Option<&str>) -> Vec<Value> {
        let Some(mut turn) = self.turn.take() else {
            return Vec::new();
        };
        self.open_forms = 0;
        let mut actions = Vec::new();
        let plan = turn.plan.clone();
        let left: Vec<String> = turn
            .calls
            .iter()
            .filter(|(id, call)| **id != plan && !call.finished)
            .map(|(id, _)| id.clone())
            .collect();
        self.leave(left);
        push(&mut self.past.ended, (turn.id.clone(), turn.last.take()));
        if let Some(call) = turn.calls.get_mut(&plan)
            && !call.finished
        {
            call.status = Some("completed".to_owned());
            call.ended_at = Some(at);
            actions.push(tool_complete(&turn.id, call, None));
        }
        let duration = (at - turn.started_ms).max(0);
        actions.push(match stop {
            "cancelled" | "interrupted" => {
                json!({"type": "chat/turnCancelled", "turnId": turn.id, "duration": duration})
            }
            "error" | "refusal" => {
                let message = error.map_or_else(
                    || format!("The agent ended the turn: {stop}"),
                    str::to_owned,
                );
                json!({
                    "type": "chat/error",
                    "turnId": turn.id,
                    "duration": duration,
                    "part": {"kind": "error", "error": {"errorType": stop, "message": message}},
                })
            }
            _ => json!({"type": "chat/turnComplete", "turnId": turn.id, "duration": duration}),
        });
        actions
    }
}

/// Most compactions whose last status is kept.
const MAX_COMPACTIONS: usize = 64;

pub(super) fn notification_part(content: &str, acp: &Value) -> Value {
    json!({
        "kind": "systemNotification",
        "content": content,
        "_meta": {"acp": acp},
    })
}

/// An ACP notice as a system notification, with its severity under
/// `_meta.acp`.
pub(crate) fn notice_part(update: &Value) -> Option<Value> {
    let title = text(update, "title")?;
    let content = match text(update, "description") {
        Some(description) if !description.is_empty() => format!("{title}\n\n{description}"),
        _ => title.to_owned(),
    };
    Some(notification_part(
        &content,
        &json!({"notice": {"severity": field(update, "severity")}}),
    ))
}

/// ACP's token counts that AHP has a field for.
pub(crate) const TOKEN_COUNTS: [(&str, &str); 3] = [
    ("inputTokens", "inputTokens"),
    ("outputTokens", "outputTokens"),
    ("cachedReadTokens", "cacheReadTokens"),
];

/// Most model rows a turn's token counts are kept apart for. Excess model
/// counts share one unattributed row.
const MAX_MODELS: usize = 16;

/// Most messages, and most ended turns, that are remembered.
const MAX_MESSAGES: usize = 256;

/// Add to a list that keeps the newest [`MAX_MESSAGES`].
fn push<T>(list: &mut VecDeque<T>, item: T) {
    if list.len() >= MAX_MESSAGES {
        list.pop_front();
    }
    list.push_back(item);
}

/// Most unfinished tool calls of ended turns that are remembered.
const MAX_LEFT_CALLS: usize = 256;

fn usage_meta(turn: &mut TurnContext) -> &mut Map<String, Value> {
    let meta = turn
        .usage
        .entry("_meta")
        .or_insert_with(|| Value::Object(Map::new()));
    if !meta.is_object() {
        *meta = Value::Object(Map::new());
    }
    meta.as_object_mut().expect("made an object above")
}

pub(super) fn add_count(counts: &mut Map<String, Value>, key: &str, count: u64) {
    let sum = counts.get(key).and_then(Value::as_u64).unwrap_or(0);
    // AHP counts are signed.
    let sum = sum.saturating_add(count).min(i64::MAX.unsigned_abs());
    counts.insert(key.to_owned(), json!(sum));
}

/// Add what one `model` used to `_meta.tokenUsage` of a turn's usage. AHP has
/// room for one model and three counts, so that has all of them, by model.
pub(super) fn add_by_model(
    meta: &mut Map<String, Value>,
    model: Option<&str>,
    tokens: &Map<String, Value>,
) {
    let mut models = meta
        .remove("tokenUsage")
        .and_then(|models| match models {
            Value::Array(models) => Some(models),
            _ => None,
        })
        .unwrap_or_default();
    let known = models
        .iter()
        .position(|entry| text(entry, "model") == model);
    let at = if let Some(at) = known {
        at
    } else if models.len() >= MAX_MODELS {
        // Once the bound is reached, an unfamiliar name is no longer known
        // separately. Keep the counts without giving them another model's name.
        let at = models
            .iter()
            .position(|entry| text(entry, "model").is_none())
            .unwrap_or(models.len() - 1);
        if let Some(entry) = models[at].as_object_mut() {
            entry.insert("model".to_owned(), Value::Null);
        }
        at
    } else {
        models.push(json!({"model": model, "usage": {}}));
        models.len() - 1
    };
    if let Some(sums) = models
        .get_mut(at)
        .and_then(|entry| entry.get_mut("usage"))
        .and_then(Value::as_object_mut)
    {
        for (key, count) in tokens {
            if let Some(count) = count.as_u64() {
                add_count(sums, key, count);
            }
        }
    }
    meta.insert("tokenUsage".to_owned(), Value::Array(models));
}

/// `chat/usage` with what the turn has used so far.
fn usage_action(turn: &TurnContext) -> Value {
    json!({"type": "chat/usage", "turnId": turn.id, "usage": turn.usage})
}

fn text_delta(turn_id: &str, part_id: &str, kind: PartKind, content: &str) -> Value {
    json!({
        "type": if kind == PartKind::Markdown { "chat/delta" } else { "chat/reasoning" },
        "turnId": turn_id,
        "partId": part_id,
        "content": content,
    })
}

fn extend(target: &mut Value, extra: Map<String, Value>) {
    if let Some(object) = target.as_object_mut() {
        object.extend(extra);
    }
}

fn turn_call<'a>(turn: &'a mut TurnContext, id: &str) -> &'a mut Call {
    turn.calls.entry(id.to_owned()).or_default()
}

/// Where [`show_servers`] puts the name in a call's `_meta`.
const SERVER_NAME: &str = "labbyServerName";

/// Show Labby's own MCP server as `labby` in what an agent sent. An MCP call
/// keeps the name that the agent has for its server, by which an approval knows
/// Labby's from others.
pub(super) fn show_servers(params: &mut Value) {
    let server = field(field(params, "update"), "rawInput").get("server");
    let server = server.cloned();
    crate::mcp_token::show_plain(params);
    let meta = params
        .get_mut("update")
        .and_then(|update| update.get_mut("_meta"))
        .and_then(Value::as_object_mut);
    if let Some(meta) = meta {
        // Never one that came with the call.
        meta.remove(SERVER_NAME);
        if let Some(server) = server.filter(|_| meta.get("is_mcp_tool_call") == Some(&json!(true)))
        {
            meta.insert(SERVER_NAME.to_owned(), server);
        }
    }
}

fn call_of<'a>(turn: &'a mut TurnContext, update: &Value) -> &'a mut Call {
    let id = update
        .get("toolCallId")
        .map(|id| id.as_str().map_or_else(|| id.to_string(), str::to_owned))
        .unwrap_or_default();
    if turn.calls.contains_key(&id) {
        let known = turn_call(turn, &id);
        // Agents often open a call with a placeholder title and name it once
        // the input is known.
        if let Some(title) = text(update, "title")
            && known.client.is_none()
        {
            title.clone_into(&mut known.display_name);
        }
        if let Some(kind) = text(update, "kind") {
            known.kind = Some(kind.to_owned());
        }
        return known;
    }
    let title = text(update, "title").unwrap_or(&id).to_owned();
    let name = text(field(field(update, "_meta"), "claudeCode"), "toolName")
        .or_else(|| text(update, "name"))
        .map(str::to_owned);
    turn.waiting = None;
    turn.parts.push(Part {
        id: id.clone(),
        kind: PartKind::ToolCall,
        message: None,
    });
    let call = turn_call(turn, &id);
    call.id.clone_from(&id);
    call.unnamed = name.is_none();
    call.name = name.unwrap_or_else(|| title.clone());
    call.display_name = title;
    call.kind = text(update, "kind").map(str::to_owned);
    call
}

/// A call's `_meta` replaces the one it had, so every lifecycle action
/// carries all of it.
fn call_meta(call: &Call) -> Map<String, Value> {
    let mut meta = Map::new();
    if is_shell_command(call) {
        meta.insert("toolKind".to_owned(), json!("terminal"));
        meta.insert("language".to_owned(), json!("shellscript"));
    }
    if let Some(started) = call.started_at {
        let mut times = json!({"startedAt": iso(started)});
        if let Some(ended) = call.ended_at {
            times["endedAt"] = json!(iso(ended));
            times["durationMs"] = json!((ended - started).max(0));
        }
        meta.insert("labby".to_owned(), times);
    }
    if let Some(by) = &call.approved_by {
        let labby = meta.entry("labby").or_insert_with(|| json!({}));
        labby["approvedBy"] = by.clone();
    }
    let mut out = Map::new();
    if !meta.is_empty() {
        out.insert("_meta".to_owned(), Value::Object(meta));
    }
    out
}

fn tool_start(turn_id: &str, call: &Call) -> Value {
    let mut action = json!({
        "type": "chat/toolCallStart",
        "turnId": turn_id,
        "toolCallId": call.id,
        "toolName": call.name,
        "displayName": call.display_name,
    });
    if let Some(client) = &call.client {
        action["contributor"] = json!({"kind": "client", "clientId": client});
    }
    extend(&mut action, call_meta(call));
    if call.unnamed {
        action["_meta"]["labby"]["unnamed"] = json!(true);
    }
    action
}

fn tool_ready(turn_id: &str, call: &mut Call) -> Value {
    call.readied = true;
    let mut action = json!({
        "type": "chat/toolCallReady",
        "turnId": turn_id,
        "toolCallId": call.id,
        "invocationMessage": call.display_name,
        "confirmed": if call.by_setting { "setting" } else { "not-needed" },
    });
    if let Some(input) = &call.input {
        action["toolInput"] = json!(input);
    }
    extend(&mut action, intention_of(call));
    extend(&mut action, call_meta(call));
    action
}

fn tool_content(turn_id: &str, call: &Call) -> Value {
    let mut action = json!({
        "type": "chat/toolCallContentChanged",
        "turnId": turn_id,
        "toolCallId": call.id,
        "content": call_content(call, None),
    });
    extend(&mut action, call_meta(call));
    action
}

fn tool_complete(turn_id: &str, call: &mut Call, raw_output: Option<&Value>) -> Value {
    let success = call.status.as_deref() == Some("completed");
    let content = call_content(call, raw_output);
    let command = call.exit.is_some() || call.kind.as_deref() == Some("execute");
    let ending = ending(&content).filter(|_| command || call.terminal_id.is_some());
    let message = ending.unwrap_or_else(|| content_text(&content));
    call.finished = true;
    let mut result = json!({"success": success, "pastTenseMessage": call.display_name});
    if !content.is_empty() {
        result["content"] = Value::Array(content);
    }
    if !success {
        let message = if message.is_empty() {
            "The tool failed".to_owned()
        } else {
            message
        };
        result["error"] = json!({"message": message});
    }
    let mut action = json!({
        "type": "chat/toolCallComplete",
        "turnId": turn_id,
        "toolCallId": call.id,
        "result": result,
    });
    extend(&mut action, call_meta(call));
    action
}

/// `pending` is the agent's word for a call it has not started, and a ready
/// of not-needed claims nobody will be asked.
fn may_ready(call: &Call) -> bool {
    call.status
        .as_deref()
        .is_some_and(|status| status != "pending")
        && !call.asked
        // A client runs its tool as soon as it sees the call as ready.
        && (call.client.is_none() || call.called)
}

/// The input that a report of a call tells. A client's tool takes only the
/// arguments, which Codex reports beside the server's and the tool's name.
fn told_input(call: &Call, report: &Value) -> Option<String> {
    let raw = report.get("rawInput").filter(|raw| !raw.is_null())?;
    let is_codex = field(field(report, "_meta"), "is_mcp_tool_call") == true;
    let codex = call.client.is_some()
        && (is_codex || call.mcp_server.is_some())
        && text(raw, "server") == Some(client_tools::SERVER);
    if !codex {
        return Some(raw.to_string());
    }
    let arguments = raw.get("arguments").filter(|raw| !raw.is_null());
    Some(arguments.map_or_else(|| "{}".to_owned(), Value::to_string))
}

/// Whether the call has this input. None at all is the same as an empty one.
fn has_input(call: &Call, input: Option<&str>) -> bool {
    let read = |json: Option<&str>| {
        let read = json.and_then(|json| serde_json::from_str::<Value>(json).ok());
        read.filter(|input| !input.is_null())
            .unwrap_or_else(|| json!({}))
    };
    read(call.input.as_deref()) == read(input)
}

fn diff_text(path: &str, old_text: &str, new_text: &str) -> String {
    let mut lines = vec![format!("--- {path}"), format!("+++ {path}")];
    if !old_text.is_empty() {
        lines.extend(old_text.split('\n').map(|line| format!("-{line}")));
    }
    if !new_text.is_empty() {
        lines.extend(new_text.split('\n').map(|line| format!("+{line}")));
    }
    lines.join("\n")
}

pub(super) fn count_lines(value: &str) -> usize {
    if value.is_empty() {
        return 0;
    }
    value.split('\n').count() - usize::from(value.ends_with('\n'))
}

/// A local path as a `file://` URI.
pub(super) fn file_uri(path: &str) -> String {
    if path.starts_with("file:") {
        path.to_owned()
    } else {
        crate::host::file_uri(std::path::Path::new(path))
    }
}

/// A diff with no before side is a creation pointing at the file; any other
/// edit is unified-diff text.
fn plain_edit(path: &str, before: Option<&str>, after: &str) -> Value {
    match before {
        None => {
            let uri = file_uri(path);
            json!({
                "type": "fileEdit",
                "after": {"uri": uri, "content": {"uri": uri}},
                "diff": {"added": count_lines(after), "removed": 0},
            })
        }
        Some(before) => json!({"type": "text", "text": diff_text(path, before, after)}),
    }
}

/// An image a tool returned inline, as embedded content.
fn image_block(inner: &Value) -> Option<Value> {
    if text(inner, "type") != Some("image") {
        return None;
    }
    let data = text(inner, "data")?;
    let mime = text(inner, "mimeType").filter(|mime| mime.starts_with("image/"))?;
    Some(json!({"type": "embeddedResource", "data": data, "contentType": mime}))
}

/// A resource a tool returned: a link stays a link, and an embedded one
/// keeps its text or data.
fn resource_block(inner: &Value) -> Option<Value> {
    match text(inner, "type")? {
        "resource_link" => {
            let mut block = json!({"type": "resource", "uri": text(inner, "uri")?});
            if let Some(mime) = text(inner, "mimeType") {
                block["contentType"] = json!(mime);
            }
            if let Some(size) = inner.get("size").and_then(Value::as_i64) {
                block["sizeHint"] = json!(size);
            }
            Some(block)
        }
        "resource" => {
            let resource = field(inner, "resource");
            if let Some(body) = text(resource, "text") {
                return Some(json!({"type": "text", "text": body}));
            }
            let data = text(resource, "blob")?;
            let mime = text(resource, "mimeType").unwrap_or("application/octet-stream");
            Some(json!({"type": "embeddedResource", "data": data, "contentType": mime}))
        }
        _ => None,
    }
}

/// The sessions a tool call's content links to.
pub(super) fn sessions_named(update: &Value) -> impl Iterator<Item = &str> {
    field(update, "content")
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| text(entry, "type") == Some("session"))
        .filter_map(|entry| text(entry, "sessionId"))
}

pub(super) fn content_blocks(update: &Value) -> Vec<Value> {
    let mut blocks = Vec::new();
    for entry in field(update, "content").as_array().into_iter().flatten() {
        match text(entry, "type") {
            Some("content") => {
                let inner = field(entry, "content");
                if text(inner, "type") == Some("text")
                    && let Some(body) = text(inner, "text")
                {
                    blocks.push(json!({"type": "text", "text": body}));
                }
                blocks.extend(image_block(inner));
                blocks.extend(resource_block(inner));
            }
            Some("diff") => {
                if let Some(unreadable) = proposed::unreadable(entry) {
                    blocks.push(json!({"type": "text", "text": unreadable}));
                } else if let Some(path) = text(entry, "path") {
                    let before = text(entry, "oldText");
                    let after = text(entry, "newText").unwrap_or_default();
                    blocks.push(plain_edit(path, before, after));
                }
            }
            _ => {}
        }
    }
    blocks
}

fn truncate(found: &str) -> String {
    if found.chars().count() > MAX_OUTPUT_CHARS {
        let kept: String = found.chars().take(MAX_OUTPUT_CHARS).collect();
        format!("{kept}\n[truncated]")
    } else {
        found.to_owned()
    }
}

/// A tool's raw output as text: a string, an `output` field, or else the
/// structured value itself as JSON, so no result is lost.
fn output_text(raw_output: &Value) -> Option<String> {
    let found = match raw_output.as_str().or_else(|| text(raw_output, "output")) {
        Some(found) => found.to_owned(),
        None if raw_output.is_null() => return None,
        None => serde_json::to_string_pretty(raw_output).ok()?,
    };
    (!found.trim().is_empty()).then(|| truncate(&found))
}

fn content_text(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter(|block| text(block, "type") == Some("text") && !proposed::is_note(block))
        .map(|block| text(block, "text").unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a call shows. `raw_output` is for one that is over, and stands in when
/// the call has nothing else to show.
fn call_content(call: &Call, raw_output: Option<&Value>) -> Vec<Value> {
    let is_text = |block: &Value| text(block, "type") == Some("text") && !proposed::is_note(block);
    let mut content = call.content.clone();
    let output = call.terminal_output.as_deref();
    if let Some(output) = output.filter(|output| !output.trim().is_empty())
        && !content.iter().any(is_text)
    {
        content.push(json!({"type": "text", "text": truncate(output)}));
    }
    if content
        .iter()
        .all(|block| text(block, "type") == Some("subagent") || proposed::is_note(block))
        && let Some(output) = raw_output.and_then(output_text)
    {
        content.insert(0, json!({"type": "text", "text": output}));
    }
    if let Some(exit) = &call.exit {
        match content.iter_mut().rfind(|block| is_text(block)) {
            Some(last) => {
                let output = text(last, "text").unwrap_or_default();
                let told = told_exit(output).filter(|_| call.claudes && exit == "[exit code 1]");
                let shown = with_exit(output, told.as_deref().unwrap_or(exit));
                last["text"] = json!(shown);
            }
            None => content.push(json!({"type": "text", "text": exit})),
        }
    }
    content
}

/// How a command ended that did not end well, as the last line of its output.
pub(crate) fn exit_note(signal: Option<&str>, code: Option<i64>) -> Option<String> {
    match (signal.filter(|signal| !signal.is_empty()), code) {
        (Some(signal), _) => Some(format!("[stopped by {signal}]")),
        (None, Some(code)) if code != 0 => Some(format!("[exit code {code}]")),
        _ => None,
    }
}

/// How the command ended whose output is in `content`, by the [`exit_note`] at
/// the end: that of ACP v2 is in the output already when it comes here.
fn ending(content: &[Value]) -> Option<String> {
    let own = content.iter().filter(|block| !proposed::is_note(block));
    let last = own.filter_map(|block| text(block, "text")).next_back()?;
    let last = last.lines().next_back()?;
    let note = last.strip_prefix('[')?.strip_suffix(']')?;
    if let Some(code) = note.strip_prefix("exit code ") {
        let code: i64 = code.parse().ok()?;
        return Some(format!("Exit code {code}"));
    }
    let signal = note.strip_prefix("stopped by ")?;
    Some(format!("Stopped by {signal}"))
}

/// The [`exit_note`] of the code that Claude tells in the first line of a failed
/// command's output. Its adapter says 1 whatever the code was.
fn told_exit(output: &str) -> Option<String> {
    let first = output.lines().next()?;
    let code = first.strip_prefix("Exit code ")?.trim().parse().ok()?;
    exit_note(None, Some(code))
}

/// A command's output with the note on how it ended, once.
fn with_exit(output: &str, exit: &str) -> String {
    let output = output.trim_end_matches('\n');
    if output.ends_with(exit) {
        output.to_owned()
    } else {
        format!("{output}\n{exit}")
    }
}

fn parsed_input(call: &Call) -> Option<Value> {
    call.input
        .as_deref()
        .and_then(|input| serde_json::from_str(input).ok())
}

/// Agents that describe a call (Claude's shell and task tools) put it in the
/// input.
fn intention_of(call: &Call) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(description) = parsed_input(call)
        .as_ref()
        .and_then(|input| text(input, "description"))
    {
        out.insert("intention".to_owned(), json!(description));
    }
    out
}

/// A terminal call renders from its input's command, so one whose command
/// is not a single string stays a plain tool.
fn is_shell_command(call: &Call) -> bool {
    if call.kind.as_deref() != Some("execute") {
        return false;
    }
    if call.input.is_none() {
        return true;
    }
    parsed_input(call).is_some_and(|input| input.get("command").is_none_or(Value::is_string))
}

fn entry_line(entry: &Value, markdown: bool) -> String {
    let status = text(entry, "status").unwrap_or("pending");
    let mark = match status {
        "completed" => Some("✓"),
        "in_progress" => Some("▶"),
        "pending" => Some("○"),
        _ => None,
    };
    let content = text(entry, "content").unwrap_or_default();
    let line = match mark {
        Some(mark) => format!("{mark} {content}"),
        None => format!("○ {content} ({status})"),
    };
    match (markdown, status) {
        (false, _) => line,
        (true, "in_progress") => format!("- **{line}**"),
        (true, _) => format!("- {line}"),
    }
}

#[cfg(test)]
#[path = "turns_token_usage_tests.rs"]
mod token_usage_tests;
