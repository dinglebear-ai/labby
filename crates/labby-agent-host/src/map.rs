//! Translation between AHP actions and ACP messages, including steering,
//! elicitation and verbatim passthrough of anything without a typed mapping.
//!
//! [`AcpMapper`] is the host's [`Mapper`]. Client actions become ACP calls:
//! `chat/turnStarted` a `session/prompt`, `chat/turnCancelled` a
//! `session/cancel`, a steering `chat/pendingMessageSet` a
//! `_session/steering`, `chat/toolCallConfirmed` and `chat/inputCompleted`
//! answers to the agent's permission and form requests. The host itself answers
//! a request that no chat can show, since AHP has no action that would.
//! Adapter messages become chat actions through a per-session `ChatMapper`, and
//! state changes always go through the `ahp` crate's reducers. Anything
//! without a mapping reaches clients verbatim under the session's
//! `_meta.acp`, so nothing is dropped.
//!
//! A prompt or steering request runs off the session's queue, so a cancel or
//! an approval can reach the agent while it waits. Its answer comes back
//! through the provider event channel, after every notification the adapter
//! sent before it, so a turn never ends ahead of its own output.
//!
//! A `session/load` replay, which the provider runtime marks with
//! [`HISTORY_STARTED_METHOD`] and [`HISTORY_LOADED_METHOD`], runs through a
//! fresh mapper into a scratch chat and reaches the chat as one
//! `chat/turnsLoaded`, as hydra-ahp's `replay.ts` does.
//!
//! The mapping is ported from hydra-ahp (MIT, Copyright (c) 2026 Sam
//! Magnuson, <https://github.com/smagnuso/hydra-ahp>): `src/bridge/mapping.ts`,
//! `turns.ts`, `elicitation.ts`, `prompt.ts` and `replay.ts`.

mod client_tools;
pub(crate) mod config;
mod cursors;
mod elicitation;
pub(crate) mod models;
pub(crate) mod offers;
mod own_names;
mod paths;
mod prompt;
mod proposed;
mod rewind;
mod rules;
mod subagents;
mod turns;

pub(crate) use cursors::CURSORS_KEY;
pub use own_names::OwnNames;
pub(crate) use turns::notice_part;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ahp::reducers::apply_action_to_chat;
use ahp_types::actions::StateAction;
use ahp_types::commands::CompletionItem;
use ahp_types::state::{
    ChatState, PendingMessageKind, ResponsePart, ToolCallConfirmationReason, ToolCallState,
};
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::client_tools::called;
use crate::host::{Dispatcher, MapContext, Mapper, Rewind, Unset};
use crate::provider::{
    AGENT_STATE_METHOD, AUTH_STATUS_METHOD, HISTORY_LOADED_METHOD, HISTORY_STARTED_METHOD, MARK,
    MESSAGE_METHOD, OFFERS_METHOD, PROMPT_TAKEN_METHOD, QUOTA_STATUS_METHOD,
    REQUEST_SETTLED_METHOD,
};
use crate::{AttachedChat, ProviderEvent, ProviderEventSink, ProviderRuntime, SessionId};

use cursors::Cursors;
use elicitation::{Folded, FormPlan};
pub(crate) use prompt::needs_option;
pub use rewind::REWIND_RESULT_METHOD;
use rewind::{REWIND_DUE_METHOD, REWIND_TIMEOUT, Rewinding};
pub(crate) use rules::{Asker, makes_rule};
use subagents::{Child, Children, close_lost};
use turns::{ChatMapper, Shown, field, now_ms, text};
pub(crate) use turns::{TOKEN_COUNTS, exit_note};

/// The answer to a prompt the mapper sent, which it delivers to itself
/// through the provider event channel.
pub const PROMPT_RESULT_METHOD: &str = "_labby/prompt_result";
/// What the id of a turn begins with that only shows a message.
pub(crate) const NOTICE_TURN: &str = "notice-";
/// Set in a [`PROMPT_RESULT_METHOD`] whose error says that the provider does not
/// take the account's login: the agent's reason, or an empty text.
pub(crate) const LOGIN_REFUSED: &str = "loginRefused";
/// Set in a [`PROMPT_RESULT_METHOD`] whose error says that the account is at a
/// limit of its plan.
pub(crate) const AT_LIMIT: &str = "atLimit";
/// The answer to a steering request the mapper sent, delivered the same way.
pub const STEER_RESULT_METHOD: &str = "_labby/steer_result";
/// The answer to a settings change the mapper sent, delivered the same way.
pub const CONFIG_RESULT_METHOD: &str = "_labby/config_result";
/// Time to check whether a turn the agent started by itself has gone quiet,
/// delivered the same way.
pub const QUIET_METHOD: &str = "_labby/turn_quiet";

/// How long an agent may take to answer a settings change before the change
/// counts as refused.
const CONFIG_TIMEOUT: Duration = Duration::from_secs(30);

/// Comes behind what the agent has sent so far. See [`Mapper::caught_up`].
const CAUGHT_UP_METHOD: &str = "_labby/caught_up";

/// Longest wait for that, should the agent never stop sending.
const CAUGHT_UP_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a turn the agent started by itself goes without output before it
/// counts as over. ACP v1 has no message that says so; v2 does, in
/// [`AGENT_STATE_METHOD`].
const QUIET_AFTER: Duration = Duration::from_secs(15);

/// How long an agent may take to end a turn that a client stopped. The next
/// message waits for that, and one that hangs would never let it go.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(30);

/// Says that [`CANCEL_TIMEOUT`] is over for a turn.
const CANCEL_OVERDUE_METHOD: &str = "_labby/cancel_overdue";

/// Says that the session of an agent that hangs is closed.
const HUNG_CLOSED_METHOD: &str = "_labby/hung_closed";

/// How long an unfinished tool call keeps such a turn open without output. A
/// quiet tool can take long, but one whose end the agent never reports must
/// not lock the chat for good.
const STUCK_AFTER: Duration = Duration::from_mins(30);

/// Most requests held until a replay is over.
const MAX_HELD_REQUESTS: usize = 64;

/// A permission request waiting for a client's confirmation.
#[derive(Debug)]
struct Parked {
    turn_id: String,
    request_id: Value,
    /// Its number among the questions about the call.
    question: u32,
    options: Vec<Value>,
    /// What the host's own lasting yes among the options saves.
    rule: Option<crate::approvals::NewRule>,
    /// The call only stands for the question, so its answer ends it.
    standalone: bool,
    /// Later requests about the same call, asked once this one is over. A chat
    /// shows one at a time.
    next: Vec<HeldRequest>,
}

/// A form, or a link to open, waiting for a client's answers.
#[derive(Debug)]
struct Form {
    turn_id: String,
    /// The AHP input request id clients answer; a refused answer asks again
    /// under a new one.
    ahp_id: String,
    request_id: Value,
    plan: FormPlan,
    revision: u32,
}

/// A turn whose prompt waits for a cancelled prompt to settle.
#[derive(Debug)]
struct Deferred {
    turn_id: String,
    started_ms: i64,
    shown: Shown,
    blocks: Vec<Value>,
    /// The settings changed ahead of it that the agent has yet to take. It is
    /// not sent if one of these fails; a later change does not count.
    after: HashSet<String>,
    /// The settings its message names, with the values the agent took for them.
    /// It is not sent under others, whatever changed meanwhile.
    asked: Vec<(String, Value)>,
}

/// A question no chat can show yet: the session's history was replaying, or
/// another question about the same tool call is open.
#[derive(Debug)]
struct HeldRequest {
    request_id: Value,
    method: String,
    params: Value,
}

/// A settings change sent to the agent and not yet answered.
#[derive(Debug)]
struct Change {
    id: String,
    key: String,
    value: Value,
    /// What the agent had when it was asked.
    before: Option<Value>,
    /// The choices it listed then.
    choices: Vec<Value>,
    /// It was still to take an earlier change of the setting to something else,
    /// so what it has after this one can be that.
    mixed: bool,
    /// Who waits for the answer, for one set on a just-started agent.
    done: Option<oneshot::Sender<Result<(), Unsettled>>>,
}

/// A `session/load` replay being folded into turns.
struct History {
    mapper: ChatMapper,
    chat: ChatState,
    title: Option<String>,
    /// The agent only reads the chat. Without having opened it, it may not know
    /// its messages and tell of none.
    unopened: bool,
}

impl History {
    fn new(mapper: ChatMapper) -> Self {
        Self {
            mapper,
            chat: scratch_chat(),
            title: None,
            unopened: false,
        }
    }

    fn apply(&mut self, actions: Vec<Value>) {
        for raw in actions {
            if let Ok(action) = serde_json::from_value::<StateAction>(raw) {
                drop(apply_action_to_chat(&mut self.chat, &action));
            }
        }
    }

    /// Close the last turn: the replay is over.
    fn close(&mut self) {
        let closed = self.mapper.close_active("end_turn", now_ms(), None);
        self.apply(closed);
    }

    /// The replayed turns, with the last one closed.
    fn finish(mut self) -> Vec<ahp_types::state::Turn> {
        self.close();
        self.chat.turns
    }
}

/// One conversation of a session: the session's own, or a subagent's.
#[derive(Default)]
struct Lane {
    mapper: Option<ChatMapper>,
    /// By tool call id.
    parked: HashMap<String, Parked>,
    /// By elicitation id.
    forms: HashMap<String, Form>,
    /// The agent's open calls of clients' tools: the id of each request, by tool
    /// call id.
    lent_calls: HashMap<String, Value>,
    history: Option<History>,
    /// When the agent last sent something for it.
    heard: Option<Instant>,
    /// A [`QUIET_METHOD`] is on its way.
    watched: bool,
}

impl Lane {
    fn mapper(&mut self) -> &mut ChatMapper {
        self.mapper.get_or_insert_with(|| ChatMapper::new(false))
    }

    /// Whether a question waits for a client's answer, or a tool for its result.
    fn asks(&self) -> bool {
        !self.parked.is_empty() || !self.forms.is_empty() || !self.lent_calls.is_empty()
    }

    /// Forget the requests of a turn that ended.
    fn drop_turn(&mut self, turn_id: &str) {
        self.parked.retain(|_, parked| parked.turn_id != turn_id);
        self.forms.retain(|_, form| form.turn_id != turn_id);
    }
}

#[derive(Default)]
struct Live {
    /// The session's own conversation.
    root: Lane,
    /// The agent's id for the session, once an update of its own named it.
    agent_id: Option<String>,
    /// An ACP v2 agent said that it is working, and will say when it stops.
    foreground: bool,
    /// The subagents the agent announced.
    children: Children,
    held_requests: Vec<HeldRequest>,
    /// The positions the agent can act at. They outlive the agent process.
    cursors: Cursors,
    /// Those from before a replay that announces them again.
    replaced_cursors: Cursors,
    /// Those from before the agent stopped to go back, for a copy that does not
    /// last.
    cursors_before: Option<Cursors>,
    /// The chat the session's turns run in.
    chat: Option<String>,
    /// A turn a client cancelled, until the agent answers its prompt.
    cancelled: Option<String>,
    /// The agent did not answer that in time, so its session is being closed.
    hangs: bool,
    /// A turn started before that answer came, or before the agent took the
    /// settings changed ahead of it or went back to an earlier point: its prompt
    /// waits, so the cancelled turn's last output cannot land in it and it runs
    /// under those settings.
    deferred: Option<Deferred>,
    /// Steering messages sent to the agent and not yet answered, by pending
    /// id with the text sent and the prompt it went beside, so one is never
    /// sent twice to the same prompt and an edit still is.
    steering: HashMap<String, (Value, Option<String>)>,
    /// What the person had Labby remember that fits the steering message with
    /// that id and text. Looked up before it is sent, as sending must not wait.
    steer_facts: Option<(String, Value, Vec<String>)>,
    /// The steering message whose facts are looked up, until it is sent.
    looks_for: Option<String>,
    /// Session config values the agent last confirmed.
    config: Map<String, Value>,
    /// The settings change the agent is working on. They go one at a time, so
    /// a session's last change is the one that stays.
    changing: Option<Change>,
    /// The agent is going back to where a client cut the chat, so no message
    /// may reach it before it answered.
    rewinding: Option<Rewinding>,
    /// A turn a client started on a chat it had cut, whose agent then did not go
    /// back, with why its message must not go out.
    refused_turn: Option<(String, String)>,
    /// The turns that went when the agent went back, until the provider knows,
    /// and whether nothing is left.
    went_back: Option<(Vec<String>, bool)>,
    /// Settings changes waiting for it, oldest first, one per key.
    changes: VecDeque<(String, Value)>,
    /// What a client's change of several settings asked for, until the agent
    /// has taken them all: one can reset another, which is then set `again`.
    together: Map<String, Value>,
    again: bool,
    /// The setting changed by itself that the agent answered with the value it
    /// had and is asked for once more, with what it had before the change.
    retried: Option<(String, Option<Value>)>,
    /// Changes counted as refused because the agent was slow. A late answer
    /// still says what the agent has now.
    overdue: HashMap<String, (String, Value)>,
    /// What each setting's last change asked for, or what the agent said it has
    /// after that.
    last: HashMap<String, Value>,
    /// The settings changed ahead of the waiting turn that did not take, each
    /// with why. Also those of a change still under way, for a turn that comes.
    refused: BTreeMap<String, String>,
    /// The settings of those changes that only a message asked for. They go with
    /// a stopped agent: that message does too.
    picked: HashSet<String>,
    /// What the agent calls the values it was asked for, and whether the ones
    /// kept from an earlier run of the host are among them.
    names: OwnNames,
    recalled: bool,
    /// A client's changes that went with a stopped agent, for the next start.
    lost: Map<String, Value>,
    /// The slash commands the agent last listed.
    commands: Vec<Value>,
    /// The chat has turns of this run of the agent.
    shown: bool,
    /// It has turns of an earlier run or its replayed history, so a replay
    /// holds nothing new.
    shown_before: bool,
    /// How many of its first turns were read without the agent opening the
    /// session. It can have more, which its first opening tells.
    only_read: usize,
    /// The host has the agent's session result. An option list or a mode the
    /// agent sends before that is newer than the result.
    attached: bool,
    early_options: Option<Value>,
    early_mode: Option<Value>,
    /// Claude went to work in a worktree, and does not say where that is.
    in_worktree: bool,
}

impl Live {
    fn mapper(&mut self) -> &mut ChatMapper {
        self.root.mapper()
    }

    /// The conversation of the subagent `child` names, or the session's own.
    fn lane(&mut self, child: Option<&str>) -> Option<&mut Lane> {
        match child {
            None => Some(&mut self.root),
            Some(id) => self.children.get_mut(id).map(|child| &mut child.lane),
        }
    }

    /// Every conversation, with the subagent's id for one that is not the
    /// session's own.
    fn lanes(&mut self) -> impl Iterator<Item = (Option<String>, &mut Lane)> {
        let children = self.children.iter_mut();
        let children = children.map(|child| (Some(child.id.clone()), &mut child.lane));
        std::iter::once((None, &mut self.root)).chain(children)
    }

    /// The subagent an adapter message is for, `None` for the session's own.
    fn child_of(&self, params: &Value) -> Option<String> {
        text(params, "sessionId")
            .filter(|id| self.children.get(id).is_some())
            .map(str::to_owned)
    }

    /// Whether the conversation's open turn, or the silence after one a client
    /// stopped, has no other sign of its end than going quiet.
    fn unreported(&mut self, child: Option<&str>) -> bool {
        match child {
            None => {
                // Silence after a cancelled prompt ends with its answer.
                let cancelled = self.cancelled.is_some();
                let mapper = self.root.mapper();
                if mapper.active_turn_id().is_some() {
                    !self.foreground && mapper.active_prompt_id().is_none() && !mapper.is_ahead()
                } else {
                    !self.foreground && mapper.is_silenced() && !cancelled
                }
            }
            Some(id) => self.children.get_mut(id).is_some_and(|child| {
                let working = child.is_working();
                let mapper = child.lane.mapper();
                !working && (mapper.active_turn_id().is_some() || mapper.is_silenced())
            }),
        }
    }

    /// Whether a settings change is with the agent or waiting to go.
    fn is_changing(&self) -> bool {
        self.changing.is_some() || !self.changes.is_empty()
    }

    /// Whether a new prompt has to wait for something the agent still does.
    fn holds_prompts(&self) -> bool {
        self.cancelled.is_some() || self.hangs || self.is_changing() || self.rewinding.is_some()
    }

    /// Whether the host may approve an MCP tool call: the agent's mode is one
    /// of Codex's own that write, and no other is on its way or among the
    /// settings clients see, `shown`. A permission profile of the person's
    /// configuration is a mode too, and can be for reading only.
    fn may_approve(&self, shown: &Map<String, Value>) -> bool {
        let restricts = |key: &str, value: &Value| match key {
            config::MODE_KEY => value != "workspace-write" && value != "agent",
            "collaboration_mode" => value != "default",
            _ => false,
        };
        let changes = self.changes.iter().map(|(key, value)| (key, value));
        self.config.contains_key(config::MODE_KEY)
            && !self
                .config
                .iter()
                .chain(
                    self.changing
                        .iter()
                        .map(|change| (&change.key, &change.value)),
                )
                .chain(self.overdue.values().map(|(key, value)| (key, value)))
                .chain(changes)
                .chain(shown)
                .any(|(key, value)| restricts(key, value))
    }

    /// Settings to change on the agent, behind those that wait.
    fn change(&mut self, change: &[(String, Value)]) {
        for (key, value) in change {
            self.changes.retain(|(waiting, _)| waiting != key);
            self.picked.remove(key);
            self.lost.remove(key);
            self.retried.take_if(|(retried, _)| retried == key);
            self.changes.push_back((key.clone(), value.clone()));
        }
        if change.len() > 1 {
            self.together.extend(change.iter().cloned());
            self.again = false;
        } else {
            let changed = |key: &String| change.iter().any(|(changed, _)| changed == key);
            self.together.retain(|key, _| !changed(key));
        }
    }

    /// The value of the last change of a setting that is on its way.
    fn coming(&self, key: &str) -> Option<&Value> {
        let waiting = self.changes.iter().find(|(waits, _)| waits == key);
        let changing = self.changing.as_ref().filter(|change| change.key == key);
        let waiting = waiting.map(|(_, value)| value);
        waiting.or_else(|| changing.map(|change| &change.value))
    }

    /// Whether the agent has what `asked` stands for.
    fn has(&self, key: &str, asked: &Value) -> bool {
        self.names.same(key, asked, self.config.get(key))
    }

    /// Note the change `id` of a setting to `value`, which the agent is asked for
    /// now. `result` is its session result.
    fn ask(&mut self, id: &str, key: &str, value: Value, result: &Value) -> &mut Change {
        let listed = config::whole_property(result, key);
        let mut overdue = self.overdue.values();
        self.changing.insert(Change {
            id: id.to_owned(),
            before: self.config.get(key).cloned(),
            choices: listed.and_then(|one| one.r#enum).unwrap_or_default(),
            mixed: overdue.any(|(late, asked)| late == key && *asked != value),
            key: key.to_owned(),
            value,
            done: None,
        })
    }

    /// Whether the agent's `answer` says that it took the `change`; `before` is
    /// what it had.
    fn took(&self, answer: &Value, change: &Change, before: Option<&Value>) -> bool {
        let (key, asked) = (&change.key, &change.value);
        let now = config::values(answer).remove(key);
        config::took(answer, key, asked, before) || self.names.answered(key, asked, now.as_ref())
    }

    /// Whether `now`, which the agent has since it took the `change`, stands for
    /// what it was asked for: not when that is another one of its choices. Its
    /// own name is kept.
    fn stands(&mut self, answer: &Value, change: &Change, now: &Value) -> bool {
        let (key, asked) = (&change.key, &change.value);
        let own = !change.mixed && !change.choices.contains(now);
        let stands = now == asked || own || self.names.answered(key, asked, Some(now));
        if stands && config::values(answer).contains_key(key) {
            self.names.note(key, asked, now, answer);
        }
        stands
    }

    /// Whether the agent can still take a change that it was too slow for, unless
    /// it was asked for what clients see now after that. It then has both to
    /// take, and asking over and over would hold up every message.
    fn may_differ(&self, key: &str) -> bool {
        let mut overdue = self.overdue.values();
        let now = self.config.get(key);
        let same = |last| self.names.same(key, last, now) || self.names.answered(key, last, now);
        overdue.any(|(late, _)| late == key) && !self.last.get(key).is_some_and(same)
    }

    /// Change what a message asks for and the agent will not have by its turn:
    /// all of it when the model is another, since that can reset the rest. An
    /// agent that was too slow to take an earlier change can still do so, so what
    /// clients see now is set again behind that. Returns what is changed.
    fn pick(&mut self, asked: &[(String, Value)]) -> Vec<(String, Value)> {
        let other = |(key, value): &&(String, Value)| match self.coming(key) {
            Some(_) => !self.names.same(key, value, self.coming(key)),
            None => self.may_differ(key) || !self.has(key, value),
        };
        let mut change: Vec<_> = match asked.first() {
            Some(model) if other(&model) => asked.to_vec(),
            _ => asked.iter().filter(other).cloned().collect(),
        };
        let not_asked: Map<String, Value> = (self.overdue.values())
            .filter(|(key, _)| self.coming(key).is_none() && self.may_differ(key))
            .filter(|(key, _)| !asked.iter().any(|(named, _)| named == key))
            .filter_map(|(key, _)| Some((key.clone(), self.config.get(key)?.clone())))
            .collect();
        change.extend(in_order(&not_asked));
        for (key, value) in &mut change {
            *value = self.names.again(key, value);
        }
        if !change.is_empty() {
            self.change(&change);
            self.picked
                .extend(change.iter().map(|(key, _)| key.clone()));
        }
        change
    }

    /// Settings a client changed that the agent has not answered for yet.
    fn pending_keys(&self) -> HashSet<String> {
        self.changing
            .iter()
            .map(|change| change.key.clone())
            .chain(self.changes.iter().map(|(key, _)| key.clone()))
            .collect()
    }

    /// Once no change is left, check that the settings changed together all
    /// have the value asked for; `taken` is what the agent just confirmed. One
    /// that another reset is sent again, once. Returns those that then still
    /// have another value, each with why.
    fn recheck(&mut self, taken: &Map<String, Value>) -> Vec<(String, String)> {
        if self.is_changing() {
            return Vec::new();
        }
        let asked = std::mem::take(&mut self.together);
        let last = std::mem::take(&mut self.again);
        let mut lost = Vec::new();
        for (key, value) in in_order(&asked) {
            let now = taken.get(&key).or_else(|| self.config.get(&key));
            if self.names.same(&key, &value, now) {
                continue;
            }
            if last {
                lost.push((key, set_instead(now)));
            } else {
                self.changes.push_back((key, value));
            }
        }
        if self.is_changing() {
            self.together = asked;
            self.again = true;
        }
        if let Some(deferred) = &self.deferred {
            for (key, why) in &lost {
                if deferred.after.contains(key) {
                    self.refused.insert(key.clone(), why.clone());
                }
            }
        }
        lost
    }

    /// End a client's turn whose message does not go out, saying why.
    fn refuse(&mut self, turn_id: &str, started_ms: i64, shown: Shown, why: &str) -> Vec<Value> {
        let cancelled = self.cancelled.is_some();
        let mapper = self.root.mapper();
        let mut actions = mapper.begin_local(turn_id, started_ms, shown);
        actions.extend(mapper.close_active("error", now_ms(), Some(why)));
        if cancelled {
            // The cancelled prompt has not settled; its trailing output is
            // still dropped.
            mapper.silence();
        }
        actions
    }

    /// The adapter is gone: what it was asked goes with it. The chat, its
    /// commands, the notices held for the next turn and the settings it last
    /// confirmed stay known, and so do the changes a client is still owed.
    /// Returns the setting of each change that was under way, with its confirmed
    /// value if it has one.
    fn stop(&mut self) -> Vec<(String, Option<Value>)> {
        let settings = self.pending_keys();
        // One with `done` is the host's own, which hears that the agent stopped.
        let clients = self.changing.take().filter(|change| change.done.is_none());
        // What a message asked for is not a client's, but the one with the agent
        // was if a message has asked for another since.
        let picked = std::mem::take(&mut self.picked);
        let clients = clients.filter(|change| {
            let waits = self.changes.iter().any(|(key, _)| *key == change.key);
            waits || !picked.contains(&change.key)
        });
        let waiting = self.changes.drain(..);
        let waiting = waiting.filter(|(key, _)| !picked.contains(key));
        // One still waiting is newer than the one the agent had.
        self.lost.extend(
            clients
                .map(|change| (change.key, change.value))
                .into_iter()
                .chain(waiting),
        );
        if self.root.history.is_some() {
            // The replay that was to name them again was cut off.
            self.cursors = std::mem::take(&mut self.replaced_cursors);
        }
        self.cursors.age();
        *self = Self {
            chat: self.chat.take(),
            config: std::mem::take(&mut self.config),
            lost: std::mem::take(&mut self.lost),
            names: std::mem::take(&mut self.names),
            recalled: self.recalled,
            commands: std::mem::take(&mut self.commands),
            shown_before: self.shown_before || self.shown,
            only_read: self.only_read,
            children: self.children.stopped(),
            cursors: std::mem::take(&mut self.cursors),
            cursors_before: self.cursors_before.take(),
            // Its request is answered with the exit, which puts the turns back.
            rewinding: self.rewinding.take(),
            refused_turn: self.refused_turn.take(),
            root: Lane {
                mapper: self.root.mapper.take().map(ChatMapper::stopped),
                ..Lane::default()
            },
            ..Self::default()
        };
        settings
            .into_iter()
            .map(|key| {
                let confirmed = self.config.get(&key).cloned();
                (key, confirmed)
            })
            .collect()
    }
}

/// The typed ACP-to-AHP mapper. Hand the same [`ProviderEventSink`] to the
/// provider runtime and the mapper.
#[derive(Clone)]
pub struct AcpMapper {
    events: ProviderEventSink,
    sessions: Arc<Mutex<HashMap<SessionId, Live>>>,
    config_timeout: Duration,
    rewind_timeout: Duration,
    cancel_timeout: Duration,
    quiet_after: Duration,
    stuck_after: Duration,
    /// Who waits for the events sent so far, by the id in the event behind
    /// them. See [`Mapper::caught_up`].
    waiting: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
}

impl std::fmt::Debug for AcpMapper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AcpMapper")
    }
}

impl AcpMapper {
    /// A mapper that sends its prompt and steering answers to `events`, the
    /// channel the host's provider event pump reads.
    #[must_use]
    pub fn new(events: ProviderEventSink) -> Self {
        Self {
            events,
            sessions: Arc::default(),
            config_timeout: CONFIG_TIMEOUT,
            rewind_timeout: REWIND_TIMEOUT,
            cancel_timeout: CANCEL_TIMEOUT,
            waiting: Arc::default(),
            quiet_after: QUIET_AFTER,
            stuck_after: STUCK_AFTER,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_rewind_timeout(mut self, limit: Duration) -> Self {
        self.rewind_timeout = limit;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_cancel_timeout(mut self, limit: Duration) -> Self {
        self.cancel_timeout = limit;
        self
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<SessionId, Live>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `f` on a session's state.
    fn with<T>(&self, session: &SessionId, f: impl FnOnce(&mut Live) -> T) -> T {
        f(self.lock().entry(session.clone()).or_default())
    }

    fn chat_of(&self, dispatcher: &Dispatcher, session: &SessionId) -> Option<String> {
        self.with(session, |live| live.chat.clone()).or_else(|| {
            dispatcher
                .session_state(&dispatcher.session_uri(session))
                .and_then(|state| state.default_chat)
        })
    }

    /// The chat of the subagent `child` names, or the session's own.
    fn chat_at(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
    ) -> Option<String> {
        match child {
            None => self.chat_of(dispatcher, session),
            Some(id) => self.with(session, |live| {
                live.children.get(id).map(|child| child.chat.clone())
            }),
        }
    }

    /// Apply actions built as JSON: chat actions to the session's chat,
    /// session actions to the session.
    fn publish(&self, dispatcher: &Dispatcher, session: &SessionId, actions: Vec<Value>) {
        self.publish_in(dispatcher, session, None, actions);
    }

    /// [`Self::publish`], with chat actions going to the chat of the subagent
    /// `child` names. Returns whether all of them applied.
    fn publish_in(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        actions: Vec<Value>,
    ) -> bool {
        if actions.is_empty() {
            return true;
        }
        let mut applied = true;
        let mut ended = false;
        let chat = self.chat_at(dispatcher, session, child);
        let session_uri = dispatcher.session_uri(session);
        // The agent's turn and the client's that its output goes on in.
        let mut moved: Option<(Value, String)> = None;
        for mut raw in actions {
            let kind = text(&raw, "type").unwrap_or_default().to_owned();
            if kind == "chat/turnStarted" {
                keep_newer_steer(dispatcher, chat.as_deref(), &mut raw);
            }
            if let Some((from, to)) = &moved
                && raw.get("turnId") == Some(from)
            {
                raw["turnId"] = json!(to);
            }
            let channel = if kind.starts_with("session/") {
                Some(session_uri.as_str())
            } else {
                chat.as_deref()
            };
            ended |= child.is_none()
                && matches!(
                    kind.as_str(),
                    "chat/turnComplete" | "chat/turnCancelled" | "chat/error"
                );
            let parsed = serde_json::from_value::<StateAction>(raw.clone());
            match (channel, parsed) {
                (Some(channel), Ok(action)) => {
                    let Err(error) = dispatcher.dispatch(channel, action) else {
                        if child.is_none() && kind == "chat/turnStarted" {
                            let turn = text(&raw, "turnId").unwrap_or_default();
                            let over = self.with(session, |live| {
                                live.shown = true;
                                live.mapper().note_shown(turn);
                                live.mapper().took_over(turn)
                            });
                            if over {
                                // By a turn the client has stopped since.
                                let end = json!({"type": "chat/turnCancelled", "turnId": turn, "duration": 0});
                                self.publish(dispatcher, session, vec![end]);
                            }
                        }
                        continue;
                    };
                    if child.is_none()
                        && kind == "chat/turnStarted"
                        && let Some(to) = self.move_open(dispatcher, session, channel, &raw)
                    {
                        moved = Some((field(&raw, "turnId").clone(), to));
                        continue;
                    }
                    applied = false;
                    tracing::debug!(surface = "agent_host", kind, error, "mapped action skipped");
                    if kind == "chat/turnStarted"
                        && let Some(id) = text(&raw, "queuedMessageId")
                    {
                        if !steer_taken(dispatcher, channel, Some(id), field(&raw, "message")) {
                            pass_through(dispatcher, session, json!({"unmapped": raw}));
                        }
                    }
                }
                _ => {
                    applied = false;
                    pass_through(dispatcher, session, json!({"unmapped": raw}));
                }
            }
        }
        if ended {
            self.settle_cursors(dispatcher, session);
        }
        applied
    }

    /// A client's turn came just before the one the agent opened in `raw`: what
    /// the agent sends shows in that one. Returns its id.
    fn move_open(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        chat: &str,
        raw: &Value,
    ) -> Option<String> {
        let open = dispatcher.chat_state(chat)?.active_turn?;
        let from = text(raw, "turnId")?;
        self.with(session, |live| {
            live.mapper().move_open(from, &open.id, Shown::of(&open))
        })
    }

    async fn start_turn<P>(
        &self,
        context: &MapContext<'_, P>,
        chat: &str,
        turn_id: &str,
        message: &Value,
        shown: Shown,
        started_ms: i64,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let chats = attached_chats(context.dispatcher, chat, message);
        let mut blocks = prompt::to_acp_prompt(message, &annotations(context, message), &chats);
        let open = context.dispatcher.has_open(chat, turn_id);
        if let Ok(blocks) = &mut blocks {
            let (dispatcher, session) = (context.dispatcher, context.session);
            let remembered = dispatcher.remembered(session, chat, turn_id, message);
            blocks.extend(
                remembered
                    .await
                    .map(|it| json!({"type": "text", "text": it})),
            );
        }
        if open && !context.dispatcher.has_open(chat, turn_id) {
            // The person stopped it while Labby looked up what to remember.
            return;
        }
        let result = agent_result(context.dispatcher, context.session);
        let asked = models::settings(&result, message);
        self.recall_names(context.dispatcher, context.session);
        let (actions, send, picked) = self.with(context.session, |live| {
            live.chat = Some(chat.to_owned());
            live.cursors.reopen(turn_id);
            // It was written for a chat that the agent did not go back to.
            let refused = live.refused_turn.take_if(|(refused, _)| refused == turn_id);
            let blocks = match refused.map_or(blocks, |(_, why)| Err(why)) {
                Err(reason) => {
                    let actions = live.refuse(turn_id, started_ms, shown, &reason);
                    return (actions, None, Vec::new());
                }
                Ok(blocks) => blocks,
            };
            // In one go with holding the prompt back, so that no answer comes
            // in between.
            let picked = live.pick(&asked);
            if !live.holds_prompts() {
                let actions = live.mapper().begin_local(turn_id, started_ms, shown);
                return (actions, Some(blocks), picked);
            }
            let mut after = live.pending_keys();
            after.extend(live.together.keys().cloned());
            live.deferred = Some(Deferred {
                turn_id: turn_id.to_owned(),
                started_ms,
                shown,
                blocks,
                after,
                asked,
            });
            (Vec::new(), None, picked)
        });
        self.publish(context.dispatcher, context.session, actions);
        if !picked.is_empty() {
            self.show_picked(context.dispatcher, context.session, picked);
            self.next_change(context.provider, context.dispatcher, context.session)
                .await;
        }
        if let Some(blocks) = send {
            self.send_prompt(context, turn_id, blocks).await;
        }
    }

    /// Show clients the settings that a message changes ahead of itself, as they
    /// see a change of their own. One that only another setting brings shows once
    /// the agent has it.
    fn show_picked(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        mut picked: Vec<(String, Value)>,
    ) {
        let config = dispatcher
            .session_state(&dispatcher.session_uri(session))
            .and_then(|state| state.config)
            .unwrap_or_else(config::empty);
        picked.retain(|(key, value)| {
            config::fits(&config, key, value) && config.values.get(key) != Some(value)
        });
        let news: Map<String, Value> = picked.into_iter().collect();
        if !news.is_empty() {
            let news = json!({"type": "session/configChanged", "config": news});
            self.publish(dispatcher, session, vec![news]);
        }
    }

    async fn send_prompt<P>(&self, context: &MapContext<'_, P>, turn_id: &str, blocks: Vec<Value>)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        self.with(context.session, |live| live.shown = true);
        let uri = context.dispatcher.session_uri(context.session);
        context.dispatcher.message_sent(&uri, turn_id);
        context.dispatcher.prompted(&uri);
        self.spawn_request(
            context.provider,
            context.session,
            "session/prompt",
            // The mark stays here: with it, the answer of an ACP v2 agent names
            // the message that opened this turn.
            json!({"prompt": blocks, MARK: {"turn": turn_id}}),
            PROMPT_RESULT_METHOD,
            json!({"turnId": turn_id}),
            None,
        )
        .await;
    }

    /// Send a request off the session's queue and deliver its answer to the
    /// mapper as `answer_method`, with `tag`'s fields and `result` or `error`.
    /// Returns once the request is queued to the adapter (or waiting in line
    /// for room), so a later cancel cannot overtake it. A request that takes
    /// longer than `limit` is answered with `timedOut` and an error; its own
    /// answer still follows, marked `late`.
    async fn spawn_request<P>(
        &self,
        provider: &P,
        session: &SessionId,
        method: &'static str,
        params: Value,
        answer_method: &'static str,
        mut tag: Value,
        limit: Option<Duration>,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let provider = provider.clone();
        let session = session.clone();
        let events = self.events.clone();
        run_apart(async move {
            let request = provider.request_in_order(&session, method, params);
            tokio::pin!(request);
            let in_time = match limit {
                Some(limit) => tokio::time::timeout(limit, &mut request).await.ok(),
                None => Some((&mut request).await),
            };
            let outcome = match in_time {
                Some(outcome) => outcome,
                None => {
                    let mut overdue = tag.clone();
                    overdue["timedOut"] = json!(true);
                    overdue["error"] = json!(NO_ANSWER);
                    let answer = ProviderEvent::Notification {
                        session_id: session.clone(),
                        method: answer_method.to_owned(),
                        params: overdue,
                    };
                    if events.send(answer).await.is_err() {
                        return;
                    }
                    tag["late"] = json!(true);
                    request.await
                }
            };
            // An answer that is there at once, as when no agent runs, must not
            // overtake the caller: its next message still carries this change.
            tokio::task::yield_now().await;
            // Until its event is in line, nothing the agent sent after it is.
            let (outcome, turnstile) = outcome;
            match outcome {
                Ok(result) => tag["result"] = result,
                Err(error) => {
                    // An exit is the host's to report, as a resumable error.
                    if matches!(error, crate::AgentHostError::ProviderExited(_)) {
                        tag["exited"] = json!(true);
                    }
                    // The agent itself said no.
                    if matches!(error, crate::AgentHostError::Provider(_)) {
                        tag["refused"] = json!(true);
                    }
                    // Asked here, because the text for people leaves out the
                    // code that says so.
                    if answer_method == PROMPT_RESULT_METHOD
                        && let crate::AgentHostError::Provider(said) = &error
                    {
                        if let Some(why) = crate::accounts::login_refused(said) {
                            tag[LOGIN_REFUSED] = json!(why);
                        }
                        let error = serde_json::from_str(said).unwrap_or(Value::Null);
                        if crate::accounts::refused_at_limit(&json!({"error": error})) {
                            tag[AT_LIMIT] = json!(true);
                        }
                    }
                    // The host logs an exit.
                    if !matches!(error, crate::AgentHostError::ProviderExited(_)) {
                        tracing::warn!(
                            surface = "agent_host",
                            %session,
                            method,
                            kind = error.kind(),
                            %error,
                            "the agent refused a request"
                        );
                    }
                    tag["error"] = json!(error.with_advice());
                }
            }
            let answer = ProviderEvent::Notification {
                session_id: session.clone(),
                method: answer_method.to_owned(),
                params: tag,
            };
            if events.send(answer).await.is_err() {
                tracing::debug!(surface = "agent_host", "provider event sink closed");
            }
            drop(turnstile);
        })
        .await;
    }

    async fn prompt_result<P>(
        &self,
        provider: &P,
        dispatcher: &Dispatcher,
        session: &SessionId,
        params: &Value,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let Some(turn_id) = text(params, "turnId") else {
            return;
        };
        if params.get("exited").is_some() {
            return;
        }
        let result = field(params, "result");
        self.prompt_used(dispatcher, session, turn_id, params);
        // ACP v2 has the reason in an answer that is no error itself.
        let failed = text(result, "stopReason") == Some("error");
        let error = text(params, "error")
            .or_else(|| text(field(result, "error"), "message").filter(|_| failed));
        let chat = self.chat_of(dispatcher, session);
        // A steered prompt's usage belongs to the turn now on screen.
        let visible = self
            .with(session, |live| {
                live.mapper().active_turn_id().map(str::to_owned)
            })
            .unwrap_or_else(|| turn_id.to_owned());
        let counted = self.with(session, |live| live.mapper().is_counted());
        let usage = prompt_usage(
            dispatcher,
            chat.as_deref(),
            &visible,
            result,
            counted,
            prompt_stopped(params),
        );
        let actions = self.with(session, |live| {
            if live.cancelled.as_deref() == Some(turn_id) {
                live.cancelled = None;
                live.mapper().unsilence();
                return Some((Vec::new(), true));
            }
            if live.mapper().active_origin_id() != Some(turn_id) {
                return None;
            }
            let stop = if error.is_some() {
                "error"
            } else {
                text(result, "stopReason").unwrap_or("end_turn")
            };
            let active = live.mapper().active_turn_id().map(str::to_owned);
            let mut actions = Vec::new();
            if let (Some(usage), Some(active)) = (usage, &active) {
                actions.push(json!({"type": "chat/usage", "turnId": active, "usage": usage}));
            }
            actions.extend(live.mapper().close_active(stop, now_ms(), error));
            live.root.drop_turn(turn_id);
            if let Some(active) = active {
                live.root.drop_turn(&active);
            }
            Some((actions, false))
        });
        let Some((actions, settled)) = actions else {
            return;
        };
        self.publish(dispatcher, session, actions);
        if settled {
            // The cancelled prompt settled, so a turn waiting on it starts.
            self.start_deferred(provider, dispatcher, session).await;
            return;
        }
        // The rest of the answer, such as its `_meta`, still reaches clients.
        let mut rest = result.as_object().cloned().unwrap_or_default();
        rest.remove("stopReason");
        rest.remove("usage");
        if !rest.is_empty() {
            pass_through(
                dispatcher,
                session,
                json!({"method": "session/prompt", "result": rest}),
            );
        }
        if self.with(session, |live| live.foreground) {
            // The agent has gone on by itself since.
            self.open_for_request(dispatcher, session, None);
        }
    }

    /// An ACP v2 agent said whether it is working. A prompt's answer ends the
    /// turn it runs; a turn the agent started by itself opens and ends here.
    fn agent_state(&self, dispatcher: &Dispatcher, session: &SessionId, params: &Value) {
        if self.with(session, |live| live.child_of(params)).is_some() {
            // A subagent's state comes in its own updates.
            return;
        }
        let state = text(params, "state");
        self.with(session, |live| {
            let working = state == Some("running");
            if working && !live.foreground && live.cancelled.is_none() {
                // New work, so not what a client stopped.
                live.mapper().unsilence();
            }
            live.foreground = working;
        });
        match state {
            Some("running") => {
                // Work found by a resume shows below the history it follows.
                if self.with(session, |live| {
                    live.root.history.is_none() && !live.mapper().is_silenced()
                }) {
                    self.open_for_request(dispatcher, session, None);
                }
            }
            Some("idle") => {
                let chat = self.chat_of(dispatcher, session);
                let open = self.with(session, |live| {
                    if live.root.history.is_some()
                        || live.cancelled.is_some()
                        || live.mapper().active_prompt_id().is_some()
                        || live.mapper().is_ahead()
                    {
                        return None;
                    }
                    let turn = live.mapper().active_turn_id().map(str::to_owned);
                    let said = turn
                        .as_deref()
                        .and_then(|id| live.mapper().last_message(id));
                    let said = said.map(str::to_owned);
                    Some((turn, live.mapper().is_counted(), said))
                });
                let Some((turn, counted, said)) = open else {
                    return;
                };
                // Read without the mapper's lock, which a starting session
                // takes while it holds the host's.
                let mut actions = Vec::new();
                let ended = turn.as_deref();
                let stopped = text(params, "stopReason") != Some("end_turn");
                if let Some(turn) = ended
                    && let Some(usage) =
                        prompt_usage(dispatcher, chat.as_deref(), turn, params, counted, stopped)
                {
                    if let Some(chat) = chat.as_deref()
                        && field(params, "usage").is_object()
                    {
                        dispatcher.record_usage(chat, Some(turn), |record, at| {
                            record.answered(at, params, stopped);
                            if let Some(said) = &said {
                                record.said(at, said);
                            }
                        });
                    }
                    actions.push(json!({"type": "chat/usage", "turnId": turn, "usage": usage}));
                }
                self.with(session, |live| {
                    // A client's turn that began meanwhile is not the one it ended.
                    if live
                        .mapper()
                        .active_turn_id()
                        .is_some_and(|now| Some(now) != ended)
                    {
                        return;
                    }
                    actions.extend(subagents::close_idle(live.mapper(), params));
                    live.root.parked.clear();
                    live.root.forms.clear();
                });
                let shown = self.publish_in(dispatcher, session, None, actions);
                if !shown && text(params, "stopReason") == Some("error") {
                    // A client's turn is open, and this failure is not its own.
                    pass_through(
                        dispatcher,
                        session,
                        json!({"method": AGENT_STATE_METHOD, "params": params}),
                    );
                }
            }
            // It no longer knows, so the turn ends when it goes quiet.
            _ => self.watch_quiet(session, None, self.quiet_after),
        }
    }

    /// Send the turn that waited for a cancelled prompt or a settings change,
    /// once neither is left.
    async fn start_deferred<P>(&self, provider: &P, dispatcher: &Dispatcher, session: &SessionId)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let started = self.with(session, |live| {
            if live.holds_prompts() {
                return None;
            }
            let refused = std::mem::take(&mut live.refused);
            let deferred = live.deferred.take()?;
            let mut actions = live.mapper().begin_local(
                &deferred.turn_id,
                deferred.started_ms,
                deferred.shown,
            );
            if refused.is_empty() {
                let other = |(key, value): &&(String, Value)| !live.has(key, value);
                let Some((key, value)) = deferred.asked.iter().find(other) else {
                    return Some((actions, Some((deferred.turn_id, deferred.blocks)), refused));
                };
                let now = live.config.get(key);
                let now = now.map_or_else(|| "nothing".to_owned(), Value::to_string);
                let error = format!(
                    "Your message was not sent: it is for {key} {value}, and that was changed to {now} meanwhile. Send it again for the one you want."
                );
                actions.extend(live.mapper().close_active("error", now_ms(), Some(&error)));
                return Some((actions, None, refused));
            }
            // It would run under settings the person had just changed.
            let why: Vec<String> = refused
                .iter()
                .map(|(key, why)| format!("{key} ({why})"))
                .collect();
            let error = format!(
                "Your message was not sent, because a settings change before it failed: {}. Check the settings, then send it again.",
                why.join(", ")
            );
            actions.extend(live.mapper().close_active("error", now_ms(), Some(&error)));
            Some((actions, None, refused))
        });
        let Some((actions, deferred, refused)) = started else {
            return;
        };
        // The turn says so, so the next message need not.
        for key in refused.keys() {
            dispatcher.change_answered(&dispatcher.session_uri(session), key, true);
        }
        self.publish(dispatcher, session, actions);
        let Some((turn_id, blocks)) = deferred else {
            return;
        };
        let context = MapContext {
            provider,
            dispatcher,
            session,
        };
        self.send_prompt(&context, &turn_id, blocks).await;
        // A steer sent while the turn waited goes out behind its prompt.
        if let Some(chat) = self.chat_of(dispatcher, session) {
            let context = MapContext {
                provider,
                dispatcher,
                session,
            };
            self.send_waiting_steer(&context, &chat).await;
        }
    }

    async fn steer<P>(&self, context: &MapContext<'_, P>, chat: &str, id: &str, message: &Value)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        // The prompt or the agent's own turn it goes into. A turn that waits for
        // the agent, a cancel or a settings change leaves the steer pending; it
        // is sent once that turn's prompt goes out.
        let open = || {
            self.with(context.session, |live| {
                let waits = live.deferred.is_some() || live.mapper().is_ahead();
                (live.mapper().active_origin_id().map(str::to_owned), waits)
            })
        };
        let (mut origin, mut waits) = open();
        if waits {
            return;
        }
        if origin.is_none() {
            // Nothing to steer: the message starts a turn of its own.
            let turn_id = uuid::Uuid::new_v4().to_string();
            let mut started = json!({
                "type": "chat/turnStarted",
                "turnId": turn_id,
                "startedAt": turns::iso(now_ms()),
                "message": message,
                "queuedMessageId": id,
            });
            keep_newer_steer(context.dispatcher, Some(chat), &mut started);
            let started = serde_json::from_value(started)
                .map_err(|error| error.to_string())
                .and_then(|started| context.dispatcher.dispatch(chat, started));
            let Err(error) = started else {
                self.start_turn(context, chat, &turn_id, message, Shown::default(), now_ms())
                    .await;
                return;
            };
            tracing::debug!(surface = "agent_host", error, "steer starts no turn");
            // Another turn came first. The steer goes into one the agent
            // opened, and follows the prompt of a client's.
            (origin, waits) = open();
            if origin.is_none() || waits {
                return;
            }
        }
        let result = agent_result(context.dispatcher, context.session);
        let asked = models::settings(&result, message);
        self.recall_names(context.dispatcher, context.session);
        let other = self.with(context.session, |live| {
            asked.iter().any(|(key, value)| !live.has(key, value))
        });
        if other {
            // It stays pending, and clients see why.
            pass_through(
                context.dispatcher,
                context.session,
                json!({"method": "_session/steering", "error": STEERS_MODEL, "pendingId": id}),
            );
            return;
        }
        let claim = (message.clone(), origin.clone());
        let sent = self.with(context.session, |live| {
            // It went out beside the agent's own turn, which is this one now.
            if let Some((sent, Some(beside))) = live.steering.get(id)
                && *sent == claim.0
                && live.root.mapper().took_over(beside)
            {
                return true;
            }
            live.looks_for.take_if(|looks_for| looks_for == id);
            live.steering.insert(id.to_owned(), claim.clone()) == Some(claim)
        });
        if sent {
            return;
        }
        let chats = attached_chats(context.dispatcher, chat, message);
        match prompt::to_acp_prompt(message, &annotations(context, message), &chats) {
            Ok(mut blocks) => {
                let (dispatcher, session) = (context.dispatcher, context.session);
                let recalled = self.with(session, |live| {
                    let found = live.steer_facts.as_ref();
                    found
                        .filter(|(of, text, _)| of == id && text == message)
                        .map(|(_, _, facts)| facts.clone())
                        .unwrap_or_default()
                });
                let remembered = dispatcher.remembered_into_turn(session, chat, id, recalled);
                blocks.extend(remembered.map(|it| json!({"type": "text", "text": it})));
                let uri = context.dispatcher.session_uri(context.session);
                context.dispatcher.prompted(&uri);
                self.spawn_request(
                    context.provider,
                    context.session,
                    "_session/steering",
                    json!({"prompt": blocks}),
                    STEER_RESULT_METHOD,
                    json!({"pendingId": id, "message": message, "origin": origin}),
                    None,
                )
                .await
            }
            Err(reason) => {
                self.with(context.session, |live| live.steering.remove(id));
                pass_through(
                    context.dispatcher,
                    context.session,
                    json!({"method": "_session/steering", "error": reason, "pendingId": id}),
                );
            }
        }
    }

    /// Look up the facts that go along with a steering message. Returns whether
    /// it still goes: not when the person stopped, edited it or took it back in
    /// the meantime, nor when the agent has it by now. One that another message
    /// took the place of goes, as both do.
    async fn recall_steer<P>(
        &self,
        context: &MapContext<'_, P>,
        chat: &str,
        id: &str,
        message: &Value,
    ) -> bool {
        // Whether the chat waits to send it, as it reads here.
        let waiting = || {
            let (steer, taken) = context.dispatcher.waiting_steer(chat)?;
            let same = serde_json::to_value(&steer.message).is_ok_and(|it| it == *message);
            Some((steer.id == id, same && !taken))
        };
        let before = waiting();
        if before == Some((true, false)) {
            return false;
        }
        self.with(context.session, |live| live.looks_for = Some(id.to_owned()));
        if let Some(facts) = context.dispatcher.recalled(context.session, message).await {
            self.with(context.session, |live| {
                live.steer_facts = Some((id.to_owned(), message.clone(), facts));
            });
        }
        // It went out in the meantime, as the turn that it waited for began.
        if self
            .with(context.session, |live| live.looks_for.take())
            .is_none()
        {
            return false;
        }
        before != Some((true, true))
            || waiting().is_some_and(|(this, as_it_was)| !this || as_it_was)
    }

    /// Send a steering message left pending while a turn was starting.
    async fn send_waiting_steer<P>(&self, context: &MapContext<'_, P>, chat: &str)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let running = self.with(context.session, |live| {
            live.mapper().active_origin_id().is_some()
        });
        let steering = context.dispatcher.waiting_steer(chat);
        if let (true, Some((steer, taken))) = (running, steering) {
            let message = serde_json::to_value(&steer.message).unwrap_or_default();
            if taken {
                steer_taken(context.dispatcher, chat, Some(&steer.id), &message);
            } else {
                self.steer(context, chat, &steer.id, &message).await;
            }
        }
    }

    fn steer_result(&self, dispatcher: &Dispatcher, session: &SessionId, params: &Value) {
        // An answer for text a client has since edited leaves the edit
        // pending, for its own answer to consume.
        let current = text(params, "pendingId").is_some_and(|pending| {
            self.with(session, |live| {
                let answered = (
                    field(params, "message").clone(),
                    text(params, "origin").map(str::to_owned),
                );
                if live.steering.get(pending) == Some(&answered) {
                    live.steering.remove(pending);
                    true
                } else {
                    false
                }
            })
        });
        let outcome = text(field(params, "result"), "outcome");
        if params.get("error").is_some() || !matches!(outcome, Some("injected" | "startedNewTurn"))
        {
            // The steering message stays pending; clients see why.
            if let Some(pending) = text(params, "pendingId") {
                dispatcher.steer_not_taken(session, pending);
            }
            pass_through(
                dispatcher,
                session,
                json!({"method": "_session/steering", "answer": params}),
            );
            return;
        }
        let pending = text(params, "pendingId").filter(|_| current);
        let message = field(params, "message");
        let origin = text(params, "origin");
        if let (Some(id), Some(chat)) = (pending, self.chat_of(dispatcher, session)) {
            // It can stay on screen until a question or a tool call is over.
            dispatcher.steer_taken(&chat, id);
        }
        if origin.is_some_and(|origin| self.with(session, |live| live.mapper().took_over(origin))) {
            // It went beside the agent's own turn, which a client's took over.
            let noted = self
                .chat_of(dispatcher, session)
                .is_some_and(|chat| steer_taken(dispatcher, &chat, pending, message));
            if !noted {
                pass_through(
                    dispatcher,
                    session,
                    json!({"method": "_session/steering", "answer": params}),
                );
            }
            return;
        }
        let turn_id = uuid::Uuid::new_v4().to_string();
        let actions = self.with(session, |live| {
            // The agent took the steer into the prompt it was sent beside;
            // once that prompt is over, it must not split a later turn.
            if live.mapper().active_origin_id() != origin {
                return None;
            }
            Some(live.mapper().steer(&turn_id, now_ms(), message, pending))
        });
        let Some(actions) = actions else {
            pass_through(
                dispatcher,
                session,
                json!({"method": "_session/steering", "answer": params}),
            );
            return;
        };
        if let Some(pending) = pending {
            dispatcher.steer_opens(session, pending, &turn_id);
        }
        self.publish(dispatcher, session, actions);
    }

    /// Record what an answered prompt used. Also when a client stopped it or
    /// its turn is over, since the tokens are spent all the same.
    fn prompt_used(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        turn_id: &str,
        params: &Value,
    ) {
        let Some(chat) = self.chat_of(dispatcher, session) else {
            return;
        };
        let (turn, message) = self.with(session, |live| {
            let mapper = live.mapper();
            // A steered prompt goes on in the turn now on screen.
            let steered = mapper.active_origin_id() == Some(turn_id);
            let shown = mapper.active_turn_id().filter(|_| steered);
            let turn = shown.unwrap_or(turn_id);
            (
                turn.to_owned(),
                mapper.last_message(turn).map(str::to_owned),
            )
        });
        let result = field(params, "result");
        let stopped = prompt_stopped(params);
        dispatcher.record_usage(&chat, Some(&turn), |usage, at| {
            usage.answered(at, result, stopped);
            if let Some(message) = &message {
                usage.said(at, message);
            }
        });
    }

    /// Record one model call's tokens, or what the session has cost so far.
    /// Not what an agent reads out again of a chat's history.
    fn update_used(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        update: &Value,
    ) {
        let kind = text(update, "sessionUpdate");
        let cost = update.get("cost").filter(|cost| cost.is_object());
        if kind != Some("token_usage") && (kind != Some("usage_update") || cost.is_none()) {
            return;
        }
        let found = self.with(session, |live| {
            let lane = live.lane(child)?;
            if lane.history.is_some() {
                return None;
            }
            let mapper = lane.mapper();
            let turn = mapper.active_turn_id();
            let message = turn.and_then(|turn| mapper.last_message(turn));
            Some((
                turn.map(str::to_owned),
                message.map(str::to_owned),
                child.and_then(|id| Some(live.children.get(id)?.chat.clone())),
            ))
        });
        let Some((turn, message, worker)) = found else {
            return;
        };
        let chat = match child {
            Some(_) => worker,
            None => self.chat_of(dispatcher, session),
        };
        let Some(chat) = chat else {
            return;
        };
        dispatcher.record_usage(&chat, turn.as_deref(), |usage, at| {
            match cost {
                Some(cost) => usage.cost(at, cost),
                None => usage.call(at, text(update, "model"), field(update, "usage")),
            }
            if let Some(message) = &message {
                usage.said(at, message);
            }
        });
    }

    fn session_update(&self, dispatcher: &Dispatcher, session: &SessionId, params: &Value) {
        let update = field(params, "update");
        let child = self.with(session, |live| {
            live.in_worktree |= rules::is_going_to_worktree(update);
            live.child_of(params)
        });
        self.update_used(dispatcher, session, child.as_deref(), update);
        if child.is_none()
            && text(update, "sessionUpdate") == Some("compaction_update")
            && text(update, "status") == Some("completed")
        {
            dispatcher.compacted(session);
        }
        if text(update, "sessionUpdate") == Some("subagent_update") {
            self.subagent_update(dispatcher, session, child.as_deref(), params);
            return;
        }
        if text(update, "sessionUpdate") == Some("cursor_update") {
            let shown = self.cursor_update(dispatcher, session, child.as_deref(), update);
            if !shown || update.get("_meta").is_some() || params.get("_meta").is_some() {
                pass_through(
                    dispatcher,
                    session,
                    json!({"method": "session/update", "params": without_mark(params)}),
                );
            }
            return;
        }
        if text(update, "sessionUpdate") == Some("session_rewound") {
            self.session_rewound(dispatcher, session, child.as_deref(), params);
            return;
        }
        if let Some(child) = &child {
            // A subagent's title, settings and commands are not the session's,
            // so they pass through. Rules go by the mode.
            if let Some(values) = config::update_values(update, || Value::Null)
                && let Some(mode) = values.get(config::MODE_KEY)
            {
                self.with(session, |live| {
                    if let Some(child) = live.children.get_mut(child) {
                        child.mode = Some(mode.clone());
                    }
                });
            }
            self.map_update(dispatcher, session, Some(child), params);
            return;
        }
        if text(update, "sessionUpdate") == Some("session_info_update") {
            self.session_info(dispatcher, session, params);
            return;
        }
        if let Some(values) = config::update_values(update, || agent_result(dispatcher, session)) {
            let pending = self.with(session, |live| {
                if live.root.history.is_some() {
                    // A replay tells what a setting once was; the session's
                    // result tells what it is.
                    return None;
                }
                if !live.attached {
                    match update.get("configOptions") {
                        Some(options) => {
                            live.early_options = Some(options.clone());
                            // The list says the mode too, and is newer.
                            if config::mode_option(update).is_some() {
                                live.early_mode = None;
                            }
                        }
                        None => live.early_mode = update.get("currentModeId").cloned(),
                    }
                }
                Some(live.pending_keys())
            });
            if let Some(pending) = pending {
                if text(update, "sessionUpdate") == Some("config_option_update") {
                    self.options_listed(dispatcher, session, update, &pending);
                }
                self.config_confirmed(dispatcher, session, values, None);
            }
            // The update's other fields (new choices, names) still reach clients.
            pass_through(
                dispatcher,
                session,
                json!({"method": "session/update", "params": params}),
            );
            return;
        }
        // The commands also pass through below, for clients that show them all.
        if text(update, "sessionUpdate") == Some("available_commands_update") {
            let commands = offers::commands(session, update);
            self.with(session, |live| live.commands = commands);
        }
        if text(update, "sessionUpdate") == Some("prompt_suggestions_update") {
            suggest(dispatcher, session, offers::suggestions(session, update));
            if update.get("_meta").is_some() || params.get("_meta").is_some() {
                pass_through(
                    dispatcher,
                    session,
                    json!({"method": "session/update", "params": params}),
                );
            }
            return;
        }
        if text(update, "sessionUpdate") == Some("notice") {
            self.idle_notice(dispatcher, session, update);
        }
        self.map_update(dispatcher, session, None, params);
    }

    /// Show an update in its conversation's chat, and pass through what has no
    /// place there.
    fn map_update(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        params: &Value,
    ) {
        let spawn = self.with(session, |live| live.spawn_call(child, params));
        let update = field(spawn.as_ref().unwrap_or(params), "update");
        let now = now_ms();
        let lent = called(update);
        let lent = lent.and_then(|name| client_tools::lent(dispatcher, session, name));
        if child.is_none() && self.with(session, |live| live.mapper().opens_turn(update)) {
            self.open_waiting(dispatcher, session);
        }
        let origins = self.with(session, |live| live.refer(child, update));
        for id in origins {
            self.show_child(dispatcher, session, &id);
        }
        let (mapped, unmapped) = self.with(session, |live| {
            let Some(lane) = live.lane(child) else {
                return (None, false);
            };
            lane.heard = Some(Instant::now());
            match &mut lane.history {
                Some(history) => {
                    let mapped = history.mapper.map(update, now).map(|actions| {
                        history.apply(actions);
                        Vec::new()
                    });
                    (mapped, history.mapper.take_unmapped())
                }
                None => {
                    lane.mapper().lent = lent;
                    let mapped = lane.mapper().map(update, now);
                    (mapped, lane.mapper().take_unmapped())
                }
            }
        });
        if child.is_none() && text(update, "sessionUpdate") == Some("usage_update") {
            let context = json!({"used": field(update, "used"), "size": field(update, "size")});
            let context = mapped.is_none().then_some(context);
            set_meta(dispatcher, session, CONTEXT_KEY, context);
        }
        let shown = without_mark(params);
        // A history that is read out again tells of nothing new.
        let past = self.with(session, |live| {
            live.lane(child).is_some_and(|lane| lane.history.is_some())
        });
        // Extension metadata, or content with no typed home, still reaches
        // clients beside what the update mapped to.
        let extended = unmapped
            || spawn.is_some()
            || update.get("_meta").is_some()
            || params.get("_meta").is_some();
        match mapped {
            Some(actions) => {
                self.publish_in(dispatcher, session, child, actions);
                self.watch_quiet(session, child, self.quiet_after);
                if extended {
                    // Only what has no typed home is not in the chat.
                    let pass = if unmapped && !past {
                        pass_through
                    } else {
                        pass_quietly
                    };
                    pass(
                        dispatcher,
                        session,
                        json!({"method": "session/update", "params": shown}),
                    );
                }
            }
            None if past => pass_quietly(
                dispatcher,
                session,
                json!({"method": "session/update", "params": shown}),
            ),
            None => {
                // The session's own shows as a turn. A subagent's chat with no
                // turn open has no place for one.
                if child.is_some()
                    && text(update, "sessionUpdate") == Some("notice")
                    && let Some(notice) = crate::summary::notices::titled(update)
                {
                    dispatcher.notify(&dispatcher.session_uri(session), &notice);
                }
                pass_through(
                    dispatcher,
                    session,
                    json!({"method": "session/update", "params": shown}),
                );
            }
        }
    }

    /// A notice with no turn running shows as a short turn of its own, which
    /// ends at once. One that arrives while a turn waits to start shows in
    /// that turn.
    fn idle_notice(&self, dispatcher: &Dispatcher, session: &SessionId, update: &Value) {
        let quiet = self.with(session, |live| {
            live.root.history.is_none() && live.mapper().active_turn_id().is_none()
        });
        let Some(part) = notice_part(update).filter(|_| quiet) else {
            return;
        };
        let Some(chat) = self.chat_of(dispatcher, session) else {
            return;
        };
        let turn_id = format!("{NOTICE_TURN}{}", uuid::Uuid::new_v4());
        let actions = [
            json!({
                "type": "chat/turnStarted",
                "turnId": turn_id,
                "startedAt": turns::iso(now_ms()),
                "message": turns::message_of("", "agent"),
            }),
            json!({"type": "chat/responsePart", "turnId": turn_id, "part": part}),
            json!({"type": "chat/turnComplete", "turnId": turn_id, "duration": 0}),
        ];
        let actions: Result<Vec<StateAction>, _> =
            actions.into_iter().map(serde_json::from_value).collect();
        let Ok(actions) = actions else {
            return;
        };
        if !dispatcher.dispatch_if_idle(&chat, actions) {
            self.with(session, |live| live.mapper().hold_notice(part));
        }
    }

    /// The agent reported config values: they become the session's, except
    /// where a client's newer change is still on its way to the agent. The ones
    /// that changed are what a restarted agent goes back to. A value for a
    /// setting the session does not have, or of the wrong type, is not one.
    /// `chosen` is the setting a client set, kept also when the agent already
    /// had that value.
    fn config_confirmed(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        mut values: Map<String, Value>,
        chosen: Option<&str>,
    ) {
        let config = dispatcher
            .session_state(&dispatcher.session_uri(session))
            .and_then(|state| state.config);
        values.retain(|key, value| {
            config
                .as_ref()
                .is_some_and(|config| config::fits(config, key, value))
        });
        let changed = self.with(session, |live| {
            let changed: Map<String, Value> = values
                .iter()
                .filter(|(key, value)| {
                    let new = live.config.get(*key) != Some(*value);
                    live.attached && (new || chosen == Some(key.as_str()))
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            live.config.extend(values.clone());
            for key in live.pending_keys() {
                values.remove(&key);
            }
            changed
        });
        if !changed.is_empty() {
            dispatcher.keep_settings(&dispatcher.session_uri(session), &changed);
        }
        if values.is_empty() {
            return;
        }
        self.publish(
            dispatcher,
            session,
            vec![json!({"type": "session/configChanged", "config": values})],
        );
    }

    /// Send a client's config change to the agent, off the session's queue so
    /// a slow agent never holds up a cancel or an approval.
    async fn change_config<P>(&self, context: &MapContext<'_, P>, change: &Map<String, Value>)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        self.with(context.session, |live| live.change(&in_order(change)));
        self.next_change(context.provider, context.dispatcher, context.session)
            .await;
    }

    /// Take over the agent's own names for values that a host before this one
    /// was told.
    fn recall_names(&self, dispatcher: &Dispatcher, session: &SessionId) {
        if self.with(session, |live| live.recalled) {
            return;
        }
        let kept = dispatcher.own_names(&dispatcher.session_uri(session));
        let result = agent_result(dispatcher, session);
        self.with(session, |live| {
            if !std::mem::replace(&mut live.recalled, true) {
                live.names = kept;
                live.names.listed(&result);
            }
        });
    }

    fn keep_names(&self, dispatcher: &Dispatcher, session: &SessionId) {
        let names = self.with(session, |live| live.recalled.then(|| live.names.clone()));
        if let Some(names) = names {
            dispatcher.keep_own_names(&dispatcher.session_uri(session), names);
        }
    }

    /// Send the next waiting settings change unless one is with the agent.
    async fn next_change<P>(&self, provider: &P, dispatcher: &Dispatcher, session: &SessionId)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        self.recall_names(dispatcher, session);
        let result = agent_result(dispatcher, session);
        let next = self.with(session, |live| {
            if live.changing.is_some() {
                return None;
            }
            let (key, value) = live.changes.pop_front()?;
            let id = uuid::Uuid::new_v4().to_string();
            let (method, params) = config::set_request(&result, &key, &value);
            let tag = json!({"id": id, "method": method});
            live.ask(&id, &key, value, &result);
            Some((method, params, tag))
        });
        if let Some((method, params, tag)) = next {
            self.spawn_request(
                provider,
                session,
                method,
                params,
                CONFIG_RESULT_METHOD,
                tag,
                Some(self.config_timeout),
            )
            .await;
        }
    }

    /// The agent answered a settings change, or took too long.
    async fn config_result<P>(
        &self,
        provider: &P,
        dispatcher: &Dispatcher,
        session: &SessionId,
        params: &Value,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        let Some(id) = text(params, "id") else {
            return;
        };
        let error = text(params, "error");
        let result = field(params, "result");
        if params.get("late").is_some() {
            // It was shown as refused, but the agent has taken it, also after
            // a newer change it answered first. One still on its way shows,
            // and goes back to this value if the agent refuses it.
            let late = self.with(session, |live| {
                let (key, value) = live.overdue.remove(id).filter(|_| error.is_none())?;
                let now = config::values(result).remove(&key);
                let took = config::took(result, &key, &value, live.config.get(&key))
                    || live.names.answered(&key, &value, now.as_ref());
                // The waiting message need not fail, unless a newer change of
                // the setting did.
                if took
                    && !live.overdue.values().any(|(newer, _)| *newer == key)
                    && live.refused.get(&key).is_some_and(|why| why == NO_ANSWER)
                {
                    live.refused.remove(&key);
                }
                Some((key, value, took))
            });
            if let Some((key, value, took)) = late {
                self.change_taken(dispatcher, session, &key, &value, result, took);
            }
            return;
        }
        // The setting goes back, and a loss this change was to mend shows again,
        // before the change is gone, so no message slips out in between.
        if let Some(error) = error {
            let failed = self.with(session, |live| {
                let change = live.changing.as_ref().filter(|change| change.id == id)?;
                let newer = live.changes.iter().any(|(next, _)| *next == change.key);
                Some((change.key.clone(), change.done.is_none(), newer))
            });
            if let Some((key, clients, newer)) = failed {
                let method = text(params, "method").unwrap_or_default();
                self.change_refused(dispatcher, session, &key, method, error, newer);
                if clients && !newer {
                    dispatcher.change_answered(&dispatcher.session_uri(session), &key, false);
                }
            }
        }
        let change = self.with(session, |live| {
            let change = live.changing.take_if(|change| change.id == id)?;
            let mut taken = Map::new();
            let mut took = error.is_none();
            let mut kept = None;
            let retried = live.retried.take_if(|(key, _)| *key == change.key);
            if params.get("timedOut").is_some() {
                live.overdue
                    .insert(id.to_owned(), (change.key.clone(), change.value.clone()));
            }
            live.last.insert(change.key.clone(), change.value.clone());
            match error {
                Some(error) => {
                    let part = live.together.remove(&change.key).is_some();
                    let ahead = match &live.deferred {
                        Some(deferred) => deferred.after.contains(&change.key),
                        // A message can still come before the rest is done.
                        None => part && live.is_changing(),
                    };
                    if ahead {
                        live.refused.insert(change.key.clone(), error.to_owned());
                    }
                }
                None => {
                    // A newer change to the same setting took after all.
                    live.refused.remove(&change.key);
                    // A setting the agent does not list now has no value, also
                    // when it is the one it says it took.
                    let has = |key: &str| {
                        key == config::MODE_KEY
                            || !field(result, "configOptions").is_array()
                            || config::lists(result, key)
                    };
                    live.config.retain(|key, _| has(key));
                    taken = config::values(result);
                    if has(&change.key) {
                        taken
                            .entry(change.key.clone())
                            .or_insert_with(|| change.value.clone());
                    }
                    let again = retried.is_some();
                    let before = retried.map_or_else(|| change.before.clone(), |(_, had)| had);
                    let now = taken.get(&change.key);
                    took = live.took(result, &change, before.as_ref());
                    let stands = took && now.is_some_and(|now| live.stands(result, &change, now));
                    if let Some(now) = now {
                        live.last.insert(change.key.clone(), now.clone());
                    }
                    let newer = live.changes.iter().any(|(key, _)| *key == change.key);
                    if live.together.contains_key(&change.key) {
                        // `recheck` looks at it once they all are answered.
                    } else if took || newer || change.done.is_some() {
                        if let Some(deferred) = &mut live.deferred {
                            deferred.after.remove(&change.key);
                            // The agent's own name for the one asked for.
                            let asked = deferred
                                .asked
                                .iter_mut()
                                .find(|(key, value)| *key == change.key && *value == change.value);
                            match (asked, now) {
                                (Some((_, value)), Some(now)) if stands => value.clone_from(now),
                                // The message is for the one asked for.
                                (Some(_), Some(_)) if took && !newer => {
                                    live.refused.insert(change.key.clone(), set_instead(now));
                                }
                                _ => {}
                            }
                        }
                    } else if again {
                        let why = set_instead(now);
                        if let Some(deferred) = &live.deferred
                            && deferred.after.contains(&change.key)
                        {
                            live.refused.insert(change.key.clone(), why.clone());
                        }
                        kept = Some((change.key.clone(), why));
                    } else {
                        // Once more, ahead of newer changes: its answer can be
                        // older than the value the agent then reports.
                        live.retried = Some((change.key.clone(), before));
                        let retry = (change.key.clone(), change.value.clone());
                        live.changes.push_front(retry);
                    }
                }
            }
            let mut lost = live.recheck(&taken);
            lost.extend(kept);
            if !live.is_changing() {
                live.picked.clear();
                match &mut live.deferred {
                    Some(deferred) => deferred.after.clear(),
                    None => live.refused.clear(),
                }
            }
            Some((change, lost, took))
        });
        // An adapter that stopped meanwhile was settled then.
        let Some((
            Change {
                key, value, done, ..
            },
            lost,
            took,
        )) = change
        else {
            return;
        };
        if error.is_none() {
            self.change_taken(dispatcher, session, &key, &value, result, took);
        }
        for (key, why) in lost {
            dispatcher.change_answered(&dispatcher.session_uri(session), &key, false);
            pass_through(
                dispatcher,
                session,
                json!({"method": "session/configChanged", "configId": key, "error": why}),
            );
        }
        if let Some(done) = done {
            // A start that was given up on no longer waits.
            let how = if params.get("refused").is_some() {
                How::Refused
            } else {
                How::NoAnswer
            };
            done.send(error.map_or(Ok(()), |why| Err(Unsettled::new(how, why))))
                .ok();
        }
        self.next_change(provider, dispatcher, session).await;
        self.start_deferred(provider, dispatcher, session).await;
    }

    /// The agent listed its options: they become the session's, and a setting
    /// it no longer has is not one a restarted agent goes back to.
    fn options_listed(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        update: &Value,
        pending: &HashSet<String>,
    ) {
        if !field(update, "configOptions").is_array() {
            return;
        }
        self.with(session, |live| live.names.listed(update));
        self.keep_names(dispatcher, session);
        refresh_config_options(dispatcher, session, update, pending);
        let uri = dispatcher.session_uri(session);
        let offered = dispatcher
            .session_state(&uri)
            .and_then(|state| state.config)
            .map(|config| config.schema.properties)
            .unwrap_or_default();
        let running = self.with(session, |live| {
            if live.attached {
                live.config.retain(|key, _| offered.contains_key(key));
            }
            live.attached
        });
        // What an agent lists while it starts can still grow.
        if running {
            dispatcher.forget_settings(&uri, |key| !offered.contains_key(key));
        }
    }

    /// The agent took a settings change: its answer lists every option it has
    /// now, which can include new ones. `took` is false when the setting
    /// is as it was.
    fn change_taken(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        key: &str,
        value: &Value,
        answer: &Value,
        took: bool,
    ) {
        let pending = self.with(session, |live| live.pending_keys());
        self.options_listed(dispatcher, session, answer, &pending);
        self.keep_names(dispatcher, session);
        let mut confirmed = config::values(answer);
        confirmed
            .entry(key.to_owned())
            .or_insert_with(|| value.clone());
        self.config_confirmed(dispatcher, session, confirmed, took.then_some(key));
        if took {
            dispatcher.change_answered(&dispatcher.session_uri(session), key, true);
        }
    }

    /// The agent refused a settings change: the setting goes back to the value
    /// it last confirmed, unless a `newer` change of it waits, and the refusal
    /// reaches clients.
    fn change_refused(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        key: &str,
        method: &str,
        error: &str,
        newer: bool,
    ) {
        let previous = self
            .with(session, |live| live.config.get(key).cloned())
            .or_else(|| config::values(&agent_result(dispatcher, session)).remove(key));
        if !newer {
            self.put_back(dispatcher, session, vec![(key.to_owned(), previous)]);
        }
        pass_through(
            dispatcher,
            session,
            json!({"method": method, "configId": key, "error": error}),
        );
    }

    /// Forget what the stopped adapter was asked and show the settings it had.
    fn stop(&self, dispatcher: &Dispatcher, session: &SessionId) {
        let confirmed = self
            .lock()
            .get_mut(session)
            .map(Live::stop)
            .unwrap_or_default();
        if !confirmed.is_empty() {
            self.put_back(dispatcher, session, confirmed);
        }
    }

    /// Show settings with the values the agent has. For one without a value the
    /// agent never said what it has, so neither does the session.
    fn put_back(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        settings: Vec<(String, Option<Value>)>,
    ) {
        if settings.iter().all(|(_, value)| value.is_some()) {
            let config: Map<String, Value> = settings
                .into_iter()
                .filter_map(|(key, value)| Some((key, value?)))
                .collect();
            self.publish(
                dispatcher,
                session,
                vec![json!({"type": "session/configChanged", "config": config})],
            );
            return;
        }
        let mut values = dispatcher
            .session_state(&dispatcher.session_uri(session))
            .and_then(|state| state.config)
            .map(|config| config.values)
            .unwrap_or_default();
        for (key, value) in settings {
            match value {
                Some(value) => values.insert(key, value),
                None => values.remove(&key),
            };
        }
        self.publish(
            dispatcher,
            session,
            vec![json!({"type": "session/configChanged", "config": values, "replace": true})],
        );
    }

    /// Set one value on a just-started agent and wait for its answer, until
    /// `deadline`. The answer comes in line with what the agent sends, so an
    /// update it sent before the change cannot undo it.
    async fn set_now<P>(
        &self,
        context: &MapContext<'_, P>,
        key: &str,
        value: &Value,
        deadline: Instant,
    ) -> Result<(), Unsettled>
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let (dispatcher, session) = (context.dispatcher, context.session);
        let config = dispatcher
            .session_state(&dispatcher.session_uri(session))
            .and_then(|state| state.config)
            .unwrap_or_else(config::empty);
        if !config.schema.properties.contains_key(key) {
            return Err(Unsettled::new(How::NotListed, NOT_OFFERED));
        }
        // Before the check of its choices: an agent can run with a value it
        // does not list.
        if self.with(session, |live| live.config.get(key) == Some(value)) {
            // Chosen all the same: the next start goes back to it.
            let chosen = Map::from_iter([(key.to_owned(), value.clone())]);
            dispatcher.keep_settings(&dispatcher.session_uri(session), &chosen);
            return Ok(());
        }
        let asks = if let Some(why) = config::refusal(&config, key, value) {
            // It can be the agent's own name for one that it offers.
            self.recall_names(dispatcher, session);
            let known = self.with(session, |live| live.names.asked_for(key, value));
            let offered = |asks: &Value| config::refusal(&config, key, asks).is_none();
            known
                .filter(offered)
                .ok_or_else(|| Unsettled::new(How::NotListed, why))?
        } else {
            value.clone()
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Unsettled::new(How::NoAnswer, NO_ANSWER));
        }
        let result = agent_result(dispatcher, session);
        let (method, params) = config::set_request(&result, key, &asks);
        let id = uuid::Uuid::new_v4().to_string();
        let (done, answered) = oneshot::channel();
        self.with(session, |live| {
            live.ask(&id, key, asks, &result).done = Some(done);
        });
        self.spawn_request(
            context.provider,
            session,
            method,
            params,
            CONFIG_RESULT_METHOD,
            json!({"id": id, "method": method}),
            Some(left),
        )
        .await;
        // The sender goes when the agent stops.
        answered
            .await
            .unwrap_or_else(|_| Err(Unsettled::new(How::NoAnswer, "the agent stopped")))
    }

    /// ACP's session info: the title becomes the session's, and every other
    /// field still reaches clients.
    fn session_info(&self, dispatcher: &Dispatcher, session: &SessionId, params: &Value) {
        let update = field(params, "update");
        if let Some(title) = text(update, "title") {
            // Only the last one of a replay says what the title is.
            let told = self.with(session, |live| match &mut live.root.history {
                Some(history) => {
                    history.title = Some(title.to_owned());
                    false
                }
                None => true,
            });
            if told {
                dispatcher.agent_titled(&dispatcher.session_uri(session), title, false);
            }
        }
        let extra = update.as_object().is_some_and(|fields| {
            fields
                .keys()
                .any(|key| key != "sessionUpdate" && key != "title")
        });
        if extra {
            pass_through(
                dispatcher,
                session,
                json!({"method": "session/update", "params": params}),
            );
        }
    }

    fn finish_history(&self, dispatcher: &Dispatcher, session: &SessionId, failed: bool) {
        let Some(mut history) = self.with(session, |live| live.root.history.take()) else {
            return;
        };
        history.close();
        let History {
            mapper,
            chat,
            title,
            unopened,
        } = history;
        // The agent opens a chat that was only read so far.
        let read = if failed || unopened || chat.turns.is_empty() {
            0
        } else {
            self.with(session, |live| std::mem::take(&mut live.only_read))
        };
        let shown = self.chat_of(dispatcher, session);
        let shown = shown.filter(|_| read > 0);
        let shown = shown.and_then(|chat| dispatcher.chat_state(&chat));
        let read = match shown.as_ref().and_then(|shown| shown.turns.get(..read)) {
            Some(turns) if !alike(turns, &chat.turns) => read,
            _ => 0,
        };
        self.with(session, |live| {
            let replaced = std::mem::take(&mut live.replaced_cursors);
            if failed {
                live.cursors = replaced;
                // The session never opened, so its agent reports no end of it.
                live.foreground = false;
            } else if read > 0 {
                live.cursors.settle(&mapper);
                live.root.mapper().replace_past(mapper.into_past());
            } else if live.shown_before {
                live.cursors.place_again(live.root.mapper());
                live.cursors.place_like(&replaced);
            } else {
                live.cursors.settle(&mapper);
                live.root.mapper().follow(mapper.into_past());
            }
        });
        self.finish_children(dispatcher, session, failed);
        if !failed {
            // A load that failed partway shows no half-replayed history.
            let first = self.with(session, |live| !live.shown_before);
            let untold = unopened && chat.turns.is_empty();
            if unopened && first {
                self.with(session, |live| live.only_read = chat.turns.len());
            }
            self.load_turns(dispatcher, session, None, chat.turns, read);
            dispatcher.forget_use(&dispatcher.session_uri(session));
            if first && !untold {
                dispatcher.shows_all(&dispatcher.session_uri(session));
            }
            if let Some(title) = title {
                dispatcher.agent_titled(&dispatcher.session_uri(session), &title, true);
            }
        }
        self.show_cursors(dispatcher, session);
        if self.with(session, |live| live.foreground) {
            self.open_for_request(dispatcher, session, None);
        }
    }

    /// Show replayed turns, above any message sent since. A chat that has turns
    /// of an earlier run of the agent has its history on screen already, except
    /// that the first `read` turns were only read: these take their place.
    fn load_turns(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        mut turns: Vec<ahp_types::state::Turn>,
        read: usize,
    ) {
        let chat = match child {
            None => self.chat_of(dispatcher, session),
            Some(id) => self.with(session, |live| {
                live.children.get(id).map(|child| child.chat.clone())
            }),
        };
        let unseen = match child {
            None => read > 0 || self.with(session, |live| !live.shown_before),
            Some(_) => chat
                .as_ref()
                .and_then(|chat| dispatcher.chat_state(chat))
                .is_some_and(|state| state.turns.is_empty()),
        };
        if turns.is_empty() || !unseen {
            return;
        }
        if child.is_none() {
            self.with(session, |live| live.shown_before = true);
        }
        // A replay does not say when a turn ran, only when it was replayed.
        for turn in &mut turns {
            turn.started_at = None;
            turn.duration = None;
        }
        let said = self.with(session, |live| {
            let lane = live.lane(child);
            lane.map(|lane| lane.mapper().messages())
        });
        dispatcher.restore_use(
            &dispatcher.session_uri(session),
            &mut turns,
            &said.unwrap_or_default(),
        );
        if child.is_none() {
            dispatcher.restore_replies(&dispatcher.session_uri(session), &mut turns);
        }
        if let Some(chat) = chat.filter(|_| read > 0) {
            dispatcher.edit_chat(&chat, |state| {
                turns.extend(state.turns.iter().skip(read).cloned());
                rewind::show_instead(state, &turns)
            });
            return;
        }
        let loaded = json!({"type": "chat/turnsLoaded", "turns": turns});
        self.publish_in(dispatcher, session, child, vec![loaded]);
    }

    /// A request that comes with no turn open shows in one the agent starts by
    /// itself: a subagent's work, or the session's own once its prompt has
    /// answered.
    fn open_for_request(&self, dispatcher: &Dispatcher, session: &SessionId, child: Option<&str>) {
        if child.is_none() {
            self.open_waiting(dispatcher, session);
        }
        let actions = self.with(session, |live| {
            // A turn opened during a replay would replace a client's.
            if child.is_none() && (live.cancelled.is_some() || live.root.history.is_some()) {
                return Vec::new();
            }
            live.lane(child).map_or_else(Vec::new, |lane| {
                lane.heard = Some(Instant::now());
                lane.mapper().open_turn(now_ms())
            })
        });
        self.publish_in(dispatcher, session, child, actions);
        self.watch_quiet(session, child, self.quiet_after);
    }

    /// What the agent sends while a turn a client started still waits for its
    /// prompt to go out shows in that turn, since a turn of its own would
    /// replace it.
    fn open_waiting(&self, dispatcher: &Dispatcher, session: &SessionId) {
        let Some(turn) = self
            .chat_of(dispatcher, session)
            .and_then(|chat| dispatcher.chat_state(&chat))
            .and_then(|state| state.active_turn)
        else {
            return;
        };
        let actions = self.with(session, |live| {
            if live.root.history.is_some()
                || live.cancelled.is_some()
                || live.mapper().active_turn_id().is_some()
            {
                return Vec::new();
            }
            live.mapper()
                .begin_ahead(&turn.id, now_ms(), Shown::of(&turn))
        });
        self.publish(dispatcher, session, actions);
    }

    /// Check later whether a turn the agent started by itself went quiet.
    fn watch_quiet(&self, session: &SessionId, child: Option<&str>, after: Duration) {
        let due = self.with(session, |live| {
            live.unreported(child)
                && live.lane(child).is_some_and(|lane| {
                    lane.history.is_none() && !std::mem::replace(&mut lane.watched, true)
                })
        });
        if !due {
            return;
        }
        let check = ProviderEvent::Notification {
            session_id: session.clone(),
            method: QUIET_METHOD.to_owned(),
            params: json!({"child": child}),
        };
        self.send_after(after, check);
    }

    /// Give the mapper `event` later.
    fn send_after(&self, wait: Duration, event: ProviderEvent) {
        let events = self.events.clone();
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            if events.send(event).await.is_err() {
                tracing::debug!(surface = "agent_host", "provider event sink closed");
            }
        });
    }

    /// An agent that did not end the stopped turn `prompt` hangs. Its session is
    /// closed, and [`Self::hung_closed`] goes on from there: every session's
    /// events wait behind this one.
    fn cancel_overdue<P>(&self, context: &MapContext<'_, P>, prompt: Option<&str>)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let hangs = self.with(context.session, |live| {
            let hangs = live.cancelled.is_some() && live.cancelled.as_deref() == prompt;
            hangs && !std::mem::replace(&mut live.hangs, true)
        });
        if !hangs {
            return;
        }
        let (provider, session) = (context.provider.clone(), context.session.clone());
        let (events, waited) = (self.events.clone(), self.cancel_timeout);
        tokio::spawn(async move {
            let closed = provider.close(&session).await;
            // One that is not there, or being closed, needs it no more.
            let failed = closed
                .err()
                .filter(|error| !matches!(error, crate::AgentHostError::NotFound(_)));
            let outcome = if failed.is_none() {
                "closed its session"
            } else {
                "it did not confirm that its session is closed"
            };
            tracing::warn!(
                surface = "agent_host",
                action = "cancel_overdue",
                %session,
                waited_ms = waited.as_millis(),
                error = failed.as_ref().map(tracing::field::display),
                outcome,
                "the agent did not end a stopped turn"
            );
            let closed = ProviderEvent::Notification {
                session_id: session,
                method: HUNG_CLOSED_METHOD.to_owned(),
                params: json!({"closed": failed.is_none()}),
            };
            if events.send(closed).await.is_err() {
                tracing::debug!(surface = "agent_host", "provider event sink closed");
            }
        });
    }

    /// The session of an agent that hung is closed: go on as if the agent had
    /// exited, unless it did meanwhile. The next message starts it again.
    fn hung_closed(&self, session: &SessionId, closed: bool) {
        if !self.with(session, |live| live.hangs) {
            return;
        }
        let reason = if closed {
            "the agent did not stop when it was asked to, so Labby closed it; send a message to start it again"
        } else {
            "the agent did not stop when it was asked to and did not let Labby close the chat, so it may still be working on the message that was stopped; if it goes on, start a new session"
        };
        let exited = ProviderEvent::Exited {
            session_id: session.clone(),
            reason: reason.to_owned(),
        };
        self.send_after(Duration::ZERO, exited);
    }

    /// End a turn the agent started by itself once it has been quiet, with no
    /// tool running and no question open, and hear the agent again after a
    /// client stopped one.
    fn end_quiet(&self, dispatcher: &Dispatcher, session: &SessionId, child: Option<&str>) {
        let limit = self.quiet_after;
        let outcome = self.with(session, |live| {
            let unreported = live.unreported(child);
            let lost = child
                .and_then(|id| live.children.get(id))
                .is_some_and(Child::is_lost);
            let lane = live.lane(child)?;
            lane.watched = false;
            if !unreported {
                return None;
            }
            let quiet = lane.heard.map_or(limit, |heard| heard.elapsed());
            if quiet < limit {
                return Some(Err(limit.saturating_sub(quiet)));
            }
            if lane.asks() || (lane.mapper().split_waits() && !lost && quiet < self.stuck_after) {
                return Some(Err(limit));
            }
            lane.mapper().unsilence();
            Some(Ok(if lost && lane.mapper().active_turn_id().is_some() {
                close_lost(lane.mapper())
            } else {
                lane.mapper().close_active("end_turn", now_ms(), None)
            }))
        });
        match outcome {
            Some(Ok(actions)) => {
                self.publish_in(dispatcher, session, child, actions);
            }
            Some(Err(left)) => self.watch_quiet(session, child, left),
            None => {}
        }
    }

    /// The agent asked for something: show it in the chat it is about.
    async fn agent_request<P>(
        &self,
        context: &MapContext<'_, P>,
        request_id: Value,
        method: String,
        params: Value,
    ) where
        P: ProviderRuntime + Clone + 'static,
    {
        if method == MESSAGE_METHOD {
            self.call_client_tool(context, request_id, &params).await;
            return;
        }
        let (dispatcher, session) = (context.dispatcher, context.session);
        let child = self.with(session, |live| live.child_of(&params));
        let child = child.as_deref();
        let asks = matches!(
            method.as_str(),
            "session/request_permission" | "elicitation/create"
        );
        // Whether a chat has a form for it, now or once its history is in.
        let has_form = match method.as_str() {
            "session/request_permission" => {
                text(field(&params, "toolCall"), "toolCallId").is_some()
            }
            "elicitation/create" => elicitation::plan(&params, "").is_some(),
            _ => false,
        };
        let hold = self.with(session, |live| {
            has_form
                && live.held_requests.len() < MAX_HELD_REQUESTS
                && live.lane(child).is_some_and(|lane| lane.history.is_some())
        });
        if hold {
            if child.is_none() {
                // The agent may load no further without its answer. Its form
                // comes once the history is in.
                pass_quietly(
                    dispatcher,
                    session,
                    json!({"method": method, "params": without_mark(&params), "requestId": request_id}),
                );
            }
            self.with(session, |live| {
                live.held_requests.push(HeldRequest {
                    request_id,
                    method,
                    params,
                });
            });
            return;
        }
        let cancelled = asks
            && self.with(session, |live| match child {
                None => live.cancelled.is_some() || live.mapper().is_silenced(),
                Some(id) => live
                    .children
                    .get_mut(id)
                    .is_some_and(|child| child.lane.mapper().is_silenced()),
            });
        if has_form && !cancelled {
            self.open_for_request(dispatcher, session, child);
        }
        if asks
            && !cancelled
            && let Some(answer) = self.approve(dispatcher, session, child, &params)
        {
            let provider = context.provider.clone();
            let session = session.clone();
            let call = text(field(&params, "toolCall"), "toolCallId");
            let tool = call.and_then(|call| {
                self.with(&session, |live| {
                    live.lane(child)?.mapper().mcp_tool(call).map(str::to_owned)
                })
            });
            // Every session's events wait behind this one.
            run_apart(async move {
                match provider.respond(&session, request_id, Ok(answer)).await {
                    Ok(()) => tracing::info!(
                        surface = "agent_host",
                        session = %session,
                        server = ?crate::mcp_token::LABBY_MCP_SERVER,
                        tool = tool.as_deref(),
                        "approved an MCP tool call as the session's client asked"
                    ),
                    // The text is the host's own, with nothing of the call.
                    Err(error) => tracing::warn!(
                        surface = "agent_host",
                        session = %session,
                        server = ?crate::mcp_token::LABBY_MCP_SERVER,
                        tool = tool.as_deref(),
                        kind = error.kind(),
                        error = %error,
                        "the approval of an MCP tool call was not delivered"
                    ),
                }
            })
            .await;
            return;
        }
        if asks
            && !cancelled
            && let Some(answer) = self.refuse_again(dispatcher, session, child, &params)
        {
            let (provider, session) = (context.provider.clone(), session.clone());
            // Every session's events wait behind this one.
            run_apart(async move {
                if let Err(error) = provider.respond(&session, request_id, Ok(answer)).await {
                    undelivered(&session, "a permission's answer", &error);
                }
            })
            .await;
            return;
        }
        let offer = if method == "session/request_permission"
            && !cancelled
            && let Some(approvals) = dispatcher.approvals()
            && let Some(ruled) = self
                .rule(dispatcher, approvals, session, child, &params)
                .await
        {
            if let Some(by) = ruled.answer
                && let Some(answer) = self.allow_by_rule(dispatcher, session, child, &params, &by)
            {
                let (provider, session) = (context.provider.clone(), session.clone());
                // Every session's events wait behind this one.
                run_apart(async move {
                    match provider.respond(&session, request_id, Ok(answer)).await {
                        Ok(()) => tracing::info!(
                            surface = "agent_host", %session, rule = by.by.id(),
                            "a call ran as its person allowed for good"
                        ),
                        Err(error) => undelivered(&session, "a rule's answer", &error),
                    }
                })
                .await;
                return;
            }
            ruled.offer
        } else {
            None
        };
        let shown = match method.as_str() {
            "session/request_permission" => {
                self.permission(dispatcher, session, child, &request_id, &params, offer)
            }
            "elicitation/create" => {
                self.elicitation(dispatcher, session, child, &request_id, &params)
            }
            _ => false,
        };
        if !shown {
            let request = HeldRequest {
                request_id,
                method,
                params,
            };
            self.answer_unshown(context, request, cancelled).await;
        }
    }

    /// Answer what no chat shows: AHP gives clients no other way to answer it,
    /// and the agent waits. Clients hear of the request and of its answer,
    /// `late` ones, that came after the turn was stopped, only of the answer.
    async fn answer_unshown<P>(&self, context: &MapContext<'_, P>, request: HeldRequest, late: bool)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let (dispatcher, session) = (context.dispatcher.clone(), context.session.clone());
        let HeldRequest {
            request_id,
            method,
            params,
        } = request;
        // A late one is sent before the agent saw the cancel, after the runtime
        // settled what was open: ACP has the client answer it as cancelled, or
        // the cancelled prompt never ends.
        let (kind, answer) = match method.as_str() {
            asked @ ("session/request_permission" | "elicitation/create") => {
                (asked, crate::provider::cancelled_answer(asked))
            }
            _ => (
                "other",
                Err(crate::provider::rpc_error_object(
                    -32601,
                    "Method not found",
                )),
            ),
        };
        if !late {
            tracing::info!(surface = "agent_host", %session, kind,
                "an agent asked something that no chat can show, so the host answered it");
            pass_through(
                &dispatcher,
                &session,
                json!({"method": method, "params": without_mark(&params), "requestId": request_id}),
            );
        }
        let settled = crate::provider::settled_params(&request_id, &method, &answer);
        let provider = context.provider.clone();
        // Every session's events wait behind this one.
        run_apart(async move {
            match provider.respond(&session, request_id, answer).await {
                Ok(()) => pass_through(
                    &dispatcher,
                    &session,
                    json!({"method": REQUEST_SETTLED_METHOD, "params": settled}),
                ),
                // NotFound: the runtime settled it already. Anything else
                // leaves the agent waiting.
                Err(error) => {
                    let what = if late {
                        "the answer to a request of a stopped turn"
                    } else {
                        "the answer to a request no chat shows"
                    };
                    undelivered(&session, what, &error);
                }
            }
        })
        .await;
    }

    /// The answer to Codex's question whether a tool of an MCP server may run,
    /// when a client asked at the session's start that the host approves the
    /// calls to Labby's own server. Only in a mode known to write.
    fn approve(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        params: &Value,
    ) -> Option<Value> {
        let uri = dispatcher.session_uri(session);
        // It has a client's change before the session's queue gets to it.
        let shown = dispatcher.session_state(&uri)?.config?.values;
        let server = self.with(session, |live| {
            if !live.may_approve(&shown) {
                return None;
            }
            let lane = live.lane(child)?;
            let server = lane.mapper().approval_server(params)?.to_owned();
            let call = text(field(params, "toolCall"), "toolCallId")?;
            // Another question about the call is open.
            (!lane.parked.contains_key(call)).then_some(server)
        })?;
        if !dispatcher.approves_mcp_server(&uri, &server) {
            return None;
        }
        // Only this call: a lasting answer would hold in read-only mode too.
        let option = field(params, "options")
            .as_array()?
            .iter()
            .find(|option| text(option, "kind") == Some("allow_once"))
            .and_then(|option| text(option, "optionId"))?;
        let actions = self.with(session, |live| {
            Some(
                live.lane(child)?
                    .mapper()
                    .approved_by_setting(field(params, "toolCall")),
            )
        })?;
        self.publish_in(dispatcher, session, child, actions);
        Some(json!({"outcome": {"outcome": "selected", "optionId": option}}))
    }

    /// Whether the chat's running turn has the call, and it was refused or has
    /// ended.
    fn is_over(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        call_id: &str,
    ) -> bool {
        self.chat_at(dispatcher, session, child)
            .and_then(|chat| dispatcher.look_at(&chat, |chat| client_tools::is_over(chat, call_id)))
            .is_some()
    }

    /// The answer to a question about a client's tool that the person has
    /// refused, which the agent has not called: that call stays refused, so an
    /// approval now would run nothing.
    fn refuse_again(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        params: &Value,
    ) -> Option<Value> {
        let call_id = text(field(params, "toolCall"), "toolCallId")?;
        let is_lent = self.with(session, |live| {
            Some(live.lane(child)?.mapper().is_uncalled_tool(call_id))
        })?;
        if !is_lent || !self.is_over(dispatcher, session, child, call_id) {
            return None;
        }
        // One that the person approved and its client is done with gives the
        // agent its result, for the input the person saw.
        let approved = self.chat_at(dispatcher, session, child).and_then(|chat| {
            dispatcher.look_at(&chat, |chat| {
                let call = client_tools::call_in(chat, call_id)?;
                let ToolCallState::Completed(done) = call else {
                    return None;
                };
                (done.confirmed != ToolCallConfirmationReason::NotNeeded).then_some(())
            })
        });
        let same_input = self.with(session, |live| {
            let lane = live.lane(child)?;
            Some(
                lane.mapper()
                    .asks_the_same(call_id, field(params, "toolCall")),
            )
        })?;
        let approved = approved.is_some() && same_input;
        let options = field(params, "options").as_array();
        let options = options.map(Vec::as_slice).unwrap_or_default();
        // Where only a lasting approval is offered, the person is asked.
        let answer = prompt::outcome(1, options, approved, None)?;
        tracing::info!(surface = "agent_host", %session, call = call_id, approved, same_input,
            "an agent asked again about a client's tool that is over, so it got the answer from before");
        Some(answer)
    }

    fn permission(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        request_id: &Value,
        params: &Value,
        offer: Option<crate::approvals::NewRule>,
    ) -> bool {
        let tool_call = field(params, "toolCall");
        let call_id = text(tool_call, "toolCallId").unwrap_or_default();
        // A call that was refused or is over takes no question any more, and the
        // agent can still ask about it: Codex asks about each part of a command
        // under the command's id. A call of its own then shows the question.
        let is_over = self.is_over(dispatcher, session, child, call_id);
        let apart = is_over.then(|| {
            let known = self.with(session, |live| {
                Some(live.lane(child)?.mapper().described(call_id, tool_call))
            });
            let mut apart = known.unwrap_or_else(|| tool_call.clone());
            apart["toolCallId"] = json!(format!("{call_id}-{}", uuid::Uuid::new_v4()));
            apart
        });
        let tool_call = apart.as_ref().unwrap_or(tool_call);
        let call_id = text(tool_call, "toolCallId").unwrap_or_default();
        let mut options: Vec<Value> = field(params, "options")
            .as_array()
            .cloned()
            .unwrap_or_default();
        let request = self.request(dispatcher, session, child, params, offer, &mut options);
        // Only ACP v2 has these on the request itself.
        let mark = field(params, MARK);
        let of_v2 = |key| text(params, key).filter(|_| mark.is_object());
        let asked = turns::Asked {
            title: of_v2("title"),
            description: of_v2("description"),
            about: request.about,
        };
        let standalone = mark["standalone"] == true || is_over;
        // Its client would run the tool for a call that only shows a question.
        let lent = called(tool_call).filter(|_| !is_over);
        let lent = lent.and_then(|name| client_tools::lent(dispatcher, session, name));
        let actions = self.with(session, |live| {
            let lane = live.lane(child)?;
            text(tool_call, "toolCallId")?;
            let turn_id = lane.mapper().active_turn_id()?.to_owned();
            if let Some(open) = lane.parked.get_mut(call_id)
                && open.turn_id == turn_id
            {
                if open.next.len() >= MAX_HELD_REQUESTS {
                    return None;
                }
                open.next.push(HeldRequest {
                    request_id: request_id.clone(),
                    method: "session/request_permission".to_owned(),
                    params: params.clone(),
                });
                return Some(None);
            }
            lane.mapper().lent = lent;
            let (question, actions) = lane
                .mapper()
                .confirmation_ready(tool_call, &options, asked)?;
            lane.parked.insert(
                call_id.to_owned(),
                Parked {
                    turn_id,
                    request_id: request_id.clone(),
                    question,
                    options,
                    rule: request.rule,
                    standalone,
                    next: Vec::new(),
                },
            );
            Some(Some(actions))
        });
        let actions = match actions {
            None => return false,
            Some(None) => return true,
            Some(Some(actions)) => actions,
        };
        let shown = self.publish_in(dispatcher, session, child, actions);
        if !shown {
            // Nobody can answer what no chat shows.
            self.with(session, |live| {
                live.lane(child).map(|lane| lane.parked.remove(call_id))
            });
        }
        shown
    }

    fn elicitation(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        child: Option<&str>,
        request_id: &Value,
        params: &Value,
    ) -> bool {
        let id = text(params, "elicitationId").map_or_else(
            || {
                format!(
                    "elicitation-{}",
                    request_id
                        .as_str()
                        .map_or_else(|| request_id.to_string(), str::to_owned)
                )
            },
            str::to_owned,
        );
        // Each request needs an answer of its own, also under an id in use.
        let taken = self.with(session, |live| {
            live.lane(child)
                .is_some_and(|lane| lane.forms.contains_key(&id))
        });
        let id = if taken {
            format!("{id}-{request_id}")
        } else {
            id
        };
        let request = self.with(session, |live| {
            let lane = live.lane(child)?;
            let turn_id = lane.mapper().active_turn_id()?.to_owned();
            let plan = elicitation::plan(params, &id)?;
            let request = plan.request.clone();
            lane.mapper().note_form(true);
            lane.forms.insert(
                id.clone(),
                Form {
                    turn_id,
                    ahp_id: id.clone(),
                    request_id: request_id.clone(),
                    plan,
                    revision: 0,
                },
            );
            Some(request)
        });
        let Some(request) = request else {
            return false;
        };
        let shown = self.publish_in(
            dispatcher,
            session,
            child,
            vec![json!({"type": "chat/inputRequested", "request": request})],
        );
        if !shown {
            let flushed = self.with(session, |live| {
                let lane = live.lane(child)?;
                lane.forms.remove(&id)?;
                Some(lane.mapper().note_form(false))
            });
            self.publish_in(dispatcher, session, child, flushed.unwrap_or_default());
        }
        shown
    }

    /// The runtime answered a request itself, so no client can any more.
    /// Returns the requests that waited for it, to ask now.
    fn request_settled(
        &self,
        dispatcher: &Dispatcher,
        session: &SessionId,
        id: &Value,
    ) -> Vec<HeldRequest> {
        let mut next = Vec::new();
        let flushed = self.with(session, |live| {
            live.held_requests.retain(|held| held.request_id != *id);
            live.lanes()
                .map(|(child, lane)| {
                    lane.parked.retain(|_, parked| {
                        parked.next.retain(|held| held.request_id != *id);
                        let open = parked.request_id != *id;
                        if !open {
                            next.append(&mut parked.next);
                        }
                        open
                    });
                    let before = lane.forms.len();
                    lane.forms.retain(|_, form| form.request_id != *id);
                    let mut flushed = Vec::new();
                    for _ in lane.forms.len()..before {
                        flushed.extend(lane.mapper().note_form(false));
                    }
                    (child, flushed)
                })
                .collect::<Vec<_>>()
        });
        for (child, actions) in flushed {
            self.publish_in(dispatcher, session, child.as_deref(), actions);
        }
        next
    }

    /// Ask what waited for another question to be over.
    async fn ask_next<P>(&self, context: &MapContext<'_, P>, next: Vec<HeldRequest>)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        for held in next {
            self.agent_request(context, held.request_id, held.method, held.params)
                .await;
        }
    }

    /// The agent withdrew a request while its work goes on, so what clients
    /// were asked closes with it.
    fn request_withdrawn(&self, dispatcher: &Dispatcher, session: &SessionId, id: &Value) {
        let closed = self.with(session, |live| {
            live.lanes()
                .map(|(child, lane)| {
                    let mut actions = Vec::new();
                    let calls: Vec<(String, bool)> = lane
                        .parked
                        .iter()
                        .filter(|(_, parked)| parked.request_id == *id)
                        .map(|(call, parked)| (call.clone(), parked.standalone))
                        .collect();
                    for (call, standalone) in calls {
                        if standalone {
                            actions.extend(end_standalone(lane.mapper(), &call, false));
                        } else {
                            actions.extend(lane.mapper().withdrawn(&call));
                        }
                    }
                    for form in lane.forms.values().filter(|form| form.request_id == *id) {
                        actions.push(json!({
                            "type": "chat/inputCompleted",
                            "requestId": form.ahp_id,
                            "response": "cancel",
                        }));
                    }
                    (child, actions)
                })
                .collect::<Vec<_>>()
        });
        for (child, actions) in closed {
            self.publish_in(dispatcher, session, child.as_deref(), actions);
        }
    }

    /// A client answered a form: fold its answers, or ask again naming the
    /// problem with the drafts kept.
    async fn answer_form<P: ProviderRuntime>(
        &self,
        context: &MapContext<'_, P>,
        chat: &str,
        request_id: &str,
        response: &Value,
        answers: Option<Map<String, Value>>,
    ) {
        let child = self.child_at(context.session, chat);
        let child = child.as_deref();
        let drafts = draft_answers(context.dispatcher.chat_state(chat).as_ref(), request_id);
        let mut flushed = Vec::new();
        let decided = self.with(context.session, |live| {
            let lane = live.lane(child)?;
            lane.heard = Some(Instant::now());
            let (key, form) = lane
                .forms
                .iter_mut()
                .find(|(_, form)| form.ahp_id == request_id)?;
            let key = key.clone();
            let action = elicitation::action_of(response);
            if action != "accept" {
                flushed = lane.mapper.as_mut()?.note_form(false);
                let form = lane.forms.remove(&key)?;
                return Some(Ok((form.request_id, json!({"action": action}))));
            }
            let mut merged = drafts;
            merged.extend(answers.unwrap_or_default());
            let problem = match elicitation::content_from(&form.plan.fields, &merged) {
                Folded::Content(content) => {
                    flushed = lane.mapper.as_mut()?.note_form(false);
                    let form = lane.forms.remove(&key)?;
                    let mut answer = json!({"action": "accept"});
                    // Only a link has nothing to fill in.
                    if form.plan.request.get("url").is_none() {
                        answer["content"] = Value::Object(content);
                    }
                    return Some(Ok((form.request_id, answer)));
                }
                Folded::Missing(field) => format!("The question {field} needs an answer."),
                Folded::Invalid(problem) => format!("Please fix: {problem}."),
            };
            form.revision += 1;
            form.ahp_id = format!("{key}#{}", form.revision);
            let mut request = form.plan.request.clone();
            request["id"] = json!(form.ahp_id);
            request["message"] = json!(problem);
            request["answers"] = Value::Object(as_drafts(&merged));
            Some(Err(request))
        });
        match decided {
            Some(Ok((id, answer))) => {
                // A split the form held lands before the agent can answer on.
                self.publish_in(context.dispatcher, context.session, child, flushed);
                if let Err(error) = context
                    .provider
                    .respond(context.session, id, Ok(answer))
                    .await
                {
                    undelivered(context.session, "a form's answer", &error);
                }
            }
            Some(Err(request)) => {
                self.publish_in(
                    context.dispatcher,
                    context.session,
                    child,
                    vec![json!({"type": "chat/inputRequested", "request": request})],
                );
            }
            None => {}
        }
    }

    async fn confirm<P: ProviderRuntime + Clone + 'static>(
        &self,
        context: &MapContext<'_, P>,
        chat: &str,
        turn_id: &str,
        tool_call_id: &str,
        approved: bool,
        selected: Option<&str>,
    ) {
        let child = self.child_at(context.session, chat);
        let child = child.as_deref();
        // The chat has the answer already, so an open question is a newer one,
        // which this does not answer.
        let asks_again = context.dispatcher.look_at(chat, |chat| {
            let call = client_tools::call_in(chat, tool_call_id)?;
            matches!(call, ToolCallState::PendingConfirmation(_)).then_some(())
        });
        let parked = self.with(context.session, |live| {
            let lane = live.lane(child)?;
            if asks_again.is_some() {
                lane.mapper().answered_too_late(tool_call_id);
                return None;
            }
            if lane
                .parked
                .get(tool_call_id)
                .is_none_or(|parked| parked.turn_id != turn_id)
            {
                // The agent took the question back, and its call gets this answer.
                if lane.mapper().is_uncalled(turn_id, tool_call_id) {
                    let flushed = lane.mapper().note_confirmed(tool_call_id);
                    return Some((None, flushed));
                }
                return None;
            }
            // Another question can be open, and the answer to it with the host
            // already. This one is not for it, and that one follows.
            let answer = lane
                .parked
                .get(tool_call_id)
                .and_then(|open| prompt::outcome(open.question, &open.options, approved, selected));
            let Some(answer) = answer else {
                lane.mapper().answered_too_late(tool_call_id);
                return None;
            };
            lane.heard = Some(Instant::now());
            let parked = lane.parked.remove(tool_call_id);
            let mut flushed = Vec::new();
            if parked.as_ref().is_some_and(|parked| parked.standalone) {
                flushed.extend(end_standalone(lane.mapper(), tool_call_id, approved));
            }
            flushed.extend(lane.mapper().note_confirmed(tool_call_id));
            parked.map(|parked| (Some((parked, answer)), flushed))
        });
        let Some((answered, flushed)) = parked else {
            return;
        };
        let Some((mut parked, mut answer)) = answered else {
            self.publish_in(context.dispatcher, context.session, child, flushed);
            return;
        };
        // A split the approval held lands before the agent can answer on.
        self.publish_in(context.dispatcher, context.session, child, flushed);
        let rule = parked.rule.take();
        // Kept first: the agent's next question can be the same one.
        if let Some(rule) = rule.filter(|_| rules::is_lasting(&mut answer, &parked.options)) {
            self.keep_rule(context.dispatcher, context.session, rule)
                .await;
        }
        if let Err(error) = context
            .provider
            .respond(context.session, parked.request_id, Ok(answer))
            .await
        {
            undelivered(context.session, "a permission's answer", &error);
        }
        self.ask_next(context, parked.next).await;
    }
}

/// End the call that stood for a permission request with no tool call: no
/// update of the agent's ever will.
fn end_standalone(mapper: &mut ChatMapper, tool_call_id: &str, approved: bool) -> Vec<Value> {
    let update = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": tool_call_id,
        "status": if approved { "completed" } else { "failed" },
    });
    mapper.map(&update, now_ms()).unwrap_or_default()
}

/// Why one setting of a just-started agent did not take.
#[derive(Debug)]
struct Unsettled {
    how: How,
    why: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    /// The agent does not list the setting or the value now. Another setting
    /// can bring it, as a model does with its effort levels.
    NotListed,
    /// The agent will not take it.
    Refused,
    /// The agent stopped or was too slow to say.
    NoAnswer,
}

impl Unsettled {
    fn new(how: How, why: impl Into<String>) -> Self {
        Self {
            how,
            why: why.into(),
        }
    }
}

/// Why a steering message with another model than the running turn's is refused.
pub(crate) const STEERS_MODEL: &str = "the agent cannot change its model or settings in the middle of a turn; queue the message, or leave its model out";

/// Why a setting the agent does not list is refused.
const NOT_OFFERED: &str = "the agent has no such setting";
/// Why a setting the agent was too slow to take is refused.
const NO_ANSWER: &str = "the agent did not answer in time";

/// Why a setting that has the value `now`, not the one asked for, is refused.
fn set_instead(now: Option<&Value>) -> String {
    now.map_or_else(
        || NOT_OFFERED.to_owned(),
        |now| format!("the agent set it to {now} instead"),
    )
}

/// The session's comments on files, if the message names any.
fn annotations<P>(context: &MapContext<'_, P>, message: &Value) -> prompt::Annotations {
    if !prompt::names(message, "annotations") {
        return prompt::Annotations::default();
    }
    let session = context.dispatcher.session_uri(context.session);
    context.dispatcher.annotations(&session)
}

/// What was said in the chats that a message in `chat` attaches.
fn attached_chats(dispatcher: &Dispatcher, chat: &str, message: &Value) -> Vec<AttachedChat> {
    if !prompt::names(message, "chat") {
        return Vec::new();
    }
    serde_json::from_value(message.clone())
        .map(|message| dispatcher.attached_chats(chat, &message))
        .unwrap_or_default()
}

/// A change's settings in the order they go to the agent: `mode` last, since
/// changing another setting, such as the model, can reset it. A mode option
/// under another id is not moved; one that is reset is set once more.
fn in_order(change: &Map<String, Value>) -> Vec<(String, Value)> {
    let mut ordered: Vec<(String, Value)> = change
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    ordered.sort_by_key(|(key, _)| key == config::MODE_KEY);
    ordered
}

/// The agent's session result as clients have it, with its current options.
fn agent_result(dispatcher: &Dispatcher, session: &SessionId) -> Value {
    dispatcher
        .session_state(&dispatcher.session_uri(session))
        .and_then(|state| state.meta)
        .and_then(|mut meta| meta.remove("acpSession"))
        .unwrap_or(Value::Null)
}

/// The agent took a steer that can have no turn of its own, because a client's
/// is open: say so there, and do not send it again. Text a client has edited
/// since stays pending. Returns whether the chat says so.
fn steer_taken(
    dispatcher: &Dispatcher,
    chat: &str,
    pending: Option<&str>,
    message: &Value,
) -> bool {
    let waiting = dispatcher
        .chat_state(chat)
        .and_then(|state| state.steering_message)
        .filter(|steering| serde_json::to_value(&steering.message).ok().as_ref() == Some(message));
    let removed = pending
        .filter(|id| waiting.is_some_and(|steering| steering.id == *id))
        .map(|id| json!({"type": "chat/pendingMessageRemoved", "kind": "steering", "id": id}));
    let open = dispatcher
        .chat_state(chat)
        .and_then(|state| state.active_turn);
    let note = open.map(|turn| {
        let said = text(message, "text").unwrap_or_default();
        let part = turns::notification_part(&format!("The agent also got: {said}"), &json!({}));
        json!({"type": "chat/responsePart", "turnId": turn.id, "part": part})
    });
    let apply = |action: Value| {
        serde_json::from_value(action)
            .map_err(|error| error.to_string())
            .and_then(|action| dispatcher.dispatch(chat, action))
            .inspect_err(|error| tracing::debug!(surface = "agent_host", error, "steer not noted"))
            .is_ok()
    };
    if let Some(removed) = removed {
        apply(removed);
    }
    note.is_some_and(apply)
}

/// A split released after a client edited its steering message must not
/// consume the edit: the newer text stays pending for its own answer.
fn keep_newer_steer(dispatcher: &Dispatcher, chat: Option<&str>, started: &mut Value) {
    let Some(pending) = text(started, "queuedMessageId") else {
        return;
    };
    let steering = chat
        .and_then(|chat| dispatcher.chat_state(chat))
        .and_then(|state| state.steering_message)
        .filter(|steering| steering.id == pending);
    if let Some(steering) = steering
        && serde_json::to_value(&steering.message).ok().as_ref() != started.get("message")
        && let Some(fields) = started.as_object_mut()
    {
        fields.remove("queuedMessageId");
    }
}

/// `chat/usage` for the token counts and the models in the `answer` that ended
/// a turn, keeping the context-window report already on it. The counts are of
/// every model the turn used, as in the [record](crate::usage), which is where
/// the turn gets them from after a restart. `stopped` when it did not end by
/// itself.
fn prompt_usage(
    dispatcher: &Dispatcher,
    chat: Option<&str>,
    turn_id: &str,
    answer: &Value,
    counted: bool,
    stopped: bool,
) -> Option<Value> {
    let usage = Some(field(answer, "usage")).filter(|usage| usage.is_object());
    let read = crate::usage::of_prompt(answer, None);
    // Claude's and Codex's adapters list the models here. AHP has room for one,
    // so with several, such as a subagent's own, none is named.
    let model = match field(field(field(answer, "_meta"), "quota"), "model_usage").as_array() {
        Some(models) if models.len() == 1 => text(&models[0], "model").filter(|m| !m.is_empty()),
        _ => None,
    };
    if usage.is_none()
        && if counted {
            model.is_none()
        } else {
            read.is_err()
        }
    {
        return None;
    }
    let shown = chat
        .and_then(|chat| dispatcher.chat_state(chat))
        .and_then(|state| state.active_turn)
        .filter(|turn| turn.id == turn_id)
        .and_then(|turn| turn.usage);
    let mut meta = shown
        .as_ref()
        .and_then(|usage| usage.meta.clone())
        .unwrap_or_default();
    // What a resumed turn used before is still part of it.
    let mut info = serde_json::to_value(shown)
        .ok()
        .and_then(|shown| shown.as_object().cloned())
        .unwrap_or_default();
    if let Some(usage) = usage {
        meta.insert("acp".to_owned(), usage.clone());
    }
    if counted {
        // The model calls' own counts stand. Codex counts each call without
        // saying which model it was.
        if let Some(model) = model {
            info.entry("model").or_insert_with(|| json!(model));
            // A sole unnamed row is Codex's late model attribution. In a
            // mixed report, an unnamed row can contain the excess of several
            // models (or known and unknown counts), not this one final name.
            if let Some([count]) = meta
                .get_mut("tokenUsage")
                .and_then(Value::as_array_mut)
                .map(Vec::as_mut_slice)
                && count["model"].is_null()
            {
                count["model"] = json!(model);
            }
        }
    } else {
        match &read {
            // Stopped before the agent counted, so what it used is not known.
            Ok(models) if stopped && crate::usage::all_zero(models) => {}
            Ok(models) => {
                let cached = chat.is_some_and(|chat| dispatcher.counts_cached_as_input(chat));
                for (model, counts) in models {
                    let tokens = counts.as_acp(cached);
                    add_tokens(&mut info, &tokens);
                    turns::add_by_model(&mut meta, model.as_deref(), &tokens);
                }
                info.remove("model");
                if let Some([only]) = meta
                    .get("tokenUsage")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    && let Some(model) = text(only, "model")
                {
                    info.insert("model".to_owned(), json!(model));
                }
            }
            // Counts that contradict each other are shown as they came.
            Err(_) => {
                if let Some(tokens) = usage.and_then(Value::as_object) {
                    add_tokens(&mut info, tokens);
                }
                if let Some(model) = model {
                    info.entry("model").or_insert_with(|| json!(model));
                }
            }
        }
    }
    info.insert("_meta".to_owned(), json!(meta));
    Some(Value::Object(info))
}

/// Whether the prompt that `params` answers did not end by itself.
fn prompt_stopped(params: &Value) -> bool {
    text(params, "error").is_some()
        || matches!(
            text(field(params, "result"), "stopReason"),
            Some("cancelled" | "error")
        )
}

/// Add ACP's token counts to those of a turn.
fn add_tokens(info: &mut Map<String, Value>, tokens: &Map<String, Value>) {
    for (from, to) in TOKEN_COUNTS {
        if let Some(count) = tokens.get(from).and_then(Value::as_u64) {
            turns::add_count(info, to, count);
        }
    }
}

/// The answers a client drafted on an open input request.
fn draft_answers(chat: Option<&ChatState>, request_id: &str) -> Map<String, Value> {
    chat.and_then(|chat| chat.active_turn.as_ref())
        .into_iter()
        .flat_map(|turn| &turn.response_parts)
        .find_map(|part| match part {
            ResponsePart::InputRequest(input) if input.request.id == request_id => {
                input.request.answers.as_ref()
            }
            _ => None,
        })
        .and_then(|answers| serde_json::to_value(answers).ok())
        .and_then(|answers| answers.as_object().cloned())
        .unwrap_or_default()
}

/// Answers as drafts, so a form asked again keeps what was typed.
fn as_drafts(answers: &Map<String, Value>) -> Map<String, Value> {
    answers
        .iter()
        .filter_map(|(key, answer)| {
            if text(answer, "state") == Some("skipped") {
                return Some((key.clone(), answer.clone()));
            }
            let value = answer.get("value")?;
            Some((key.clone(), json!({"state": "draft", "value": value})))
        })
        .collect()
}

/// A `config_option_update` lists every option the agent has now: it becomes
/// the agent's result under `_meta.acpSession`, which later changes are sent
/// by, and the session config schema, so new options and choices can be set.
/// A `session/set_config_option` answer lists them too. `pending` names keys a
/// client changed that the agent has not answered yet: they keep the value the
/// state has.
fn refresh_config_options(
    dispatcher: &Dispatcher,
    session: &SessionId,
    update: &Value,
    pending: &HashSet<String>,
) {
    let Some(options) = update
        .get("configOptions")
        .filter(|options| options.is_array())
    else {
        return;
    };
    let uri = dispatcher.session_uri(session);
    let current = dispatcher
        .session_state(&uri)
        .and_then(|state| state.config)
        .map(|config| config.values)
        .unwrap_or_default();
    let mut result = agent_result(dispatcher, session);
    if !result.is_object() {
        result = json!({});
    }
    result["configOptions"] = options.clone();
    // With no options and no modes left, the session has no settings. The
    // stored result holds the starting mode; a value the update does not list
    // (the mode, once changed) stays as last confirmed, and so does one still
    // waiting on the agent.
    let mut config = config::session_config(&result).unwrap_or_else(config::empty);
    let listed = config::values(update);
    for (key, value) in current {
        let keep = !listed.contains_key(&key) || pending.contains(&key);
        if keep && config.schema.properties.contains_key(&key) {
            config.values.insert(key, value);
        }
    }
    dispatcher.set_session_config(&uri, config, pending);
    let changed = dispatcher.update_meta(&uri, |meta| {
        meta.insert("acpSession".to_owned(), result);
    });
    if let Err(error) = changed {
        tracing::debug!(
            surface = "agent_host",
            error,
            "config options refresh skipped"
        );
    }
}

/// An adapter message as clients get it, without the mapper's own [`MARK`].
fn without_mark(params: &Value) -> Value {
    let mut params = params.clone();
    for holder in ["", "/update"] {
        if let Some(fields) = params.pointer_mut(holder).and_then(Value::as_object_mut) {
            fields.remove(MARK);
        }
    }
    params
}

/// Send an adapter message to clients verbatim, as the session's
/// `_meta.acp`.
pub(crate) fn pass_through(dispatcher: &Dispatcher, session: &SessionId, acp: Value) {
    let passed = dispatcher.pass_through(&dispatcher.session_uri(session), acp);
    if let Err(error) = passed {
        tracing::debug!(
            surface = "agent_host",
            error,
            "passthrough dispatch skipped"
        );
    }
}

/// [`pass_through`] of what the chat shows too, or of what happened long ago,
/// so that it is no notice.
fn pass_quietly(dispatcher: &Dispatcher, session: &SessionId, acp: Value) {
    let passed = dispatcher.update_meta(&dispatcher.session_uri(session), |meta| {
        meta.insert("acp".to_owned(), acp);
    });
    if let Err(error) = passed {
        tracing::debug!(
            surface = "agent_host",
            error,
            "passthrough dispatch skipped"
        );
    }
}

/// Replace the prompts the agent suggests.
pub(crate) fn suggest(dispatcher: &Dispatcher, session: &SessionId, suggestions: Vec<Value>) {
    let suggestions = (!suggestions.is_empty()).then_some(Value::Array(suggestions));
    set_meta(dispatcher, session, offers::SUGGESTIONS_KEY, suggestions);
}

/// The session `_meta` keys that hold what the agent said of its login and its
/// quota (ACP `auth/status` and `quota/status`), and which of `fork`, `delete`
/// and `title` it offers.
pub(crate) const AUTH_KEY: &str = "acpAuth";
pub(crate) const QUOTA_KEY: &str = "acpQuota";
const OFFERS_KEY: &str = "acpOffers";

/// The session `_meta` key for the context window the agent reported with no
/// turn open, such as after a replay. A turn that reports its own removes it.
pub(crate) const CONTEXT_KEY: &str = "acpContext";

/// Forget what only the last run of the agent said.
pub(crate) fn forget_run(dispatcher: &Dispatcher, session: &SessionId) {
    suggest(dispatcher, session, Vec::new());
    for key in [AUTH_KEY, QUOTA_KEY, OFFERS_KEY] {
        set_meta(dispatcher, session, key, None);
    }
}

/// Set or remove a session `_meta` key of the host's own, which the next
/// passthrough leaves there.
fn set_meta(dispatcher: &Dispatcher, session: &SessionId, key: &str, value: Option<Value>) {
    let uri = dispatcher.session_uri(session);
    if meta_of(dispatcher, session, key) == value {
        return;
    }
    let changed = dispatcher.update_meta(&uri, |meta| {
        match value {
            Some(value) => meta.insert(key.to_owned(), value),
            None => meta.remove(key),
        };
    });
    if let Err(error) = changed {
        tracing::debug!(
            surface = "agent_host",
            error,
            key,
            "session metadata skipped"
        );
    }
}

fn meta_of(dispatcher: &Dispatcher, session: &SessionId, key: &str) -> Option<Value> {
    dispatcher
        .session_state(&dispatcher.session_uri(session))
        .and_then(|state| state.meta)
        .and_then(|meta| meta.get(key).cloned())
}

fn has_meta(dispatcher: &Dispatcher, session: &SessionId, key: &str) -> bool {
    meta_of(dispatcher, session, key).is_some()
}

impl<P> Mapper<P> for AcpMapper
where
    P: ProviderRuntime + Clone + 'static,
{
    async fn client_action(&self, context: MapContext<'_, P>, channel: &str, action: &StateAction) {
        match action {
            StateAction::ChatTurnStarted(start) => {
                let message = serde_json::to_value(&start.message).unwrap_or_default();
                self.start_turn(
                    &context,
                    channel,
                    &start.turn_id,
                    &message,
                    Shown::default(),
                    now_ms(),
                )
                .await;
                self.send_waiting_steer(&context, channel).await;
            }
            StateAction::ChatTurnResume(resume) => {
                // The turn failed when its agent stopped; send its message again
                // to the reattached agent, keeping what the turn already shows.
                let active = context
                    .dispatcher
                    .chat_state(channel)
                    .and_then(|state| state.active_turn)
                    .filter(|turn| turn.id == resume.turn_id);
                if let Some(turn) = active {
                    let message = serde_json::to_value(&turn.message).unwrap_or_default();
                    let shown = Shown::of(&turn);
                    // It lasts from its first start, as clients compute its end.
                    let started_ms = turn
                        .started_at
                        .parse::<jiff::Timestamp>()
                        .map_or_else(|_| now_ms(), jiff::Timestamp::as_millisecond);
                    self.start_turn(
                        &context,
                        channel,
                        &resume.turn_id,
                        &message,
                        shown,
                        started_ms,
                    )
                    .await;
                    self.send_waiting_steer(&context, channel).await;
                }
            }
            StateAction::ChatTurnCancelled(cancelled)
                if let Some(child) = self.child_at(context.session, channel) =>
            {
                self.cancel_child(&context, &child, &cancelled.turn_id)
                    .await;
            }
            StateAction::ChatTurnCancelled(cancelled) => {
                let actions = self.with(context.session, |live| {
                    live.root.drop_turn(&cancelled.turn_id);
                    if live
                        .deferred
                        .as_ref()
                        .is_some_and(|deferred| deferred.turn_id == cancelled.turn_id)
                    {
                        // Its prompt was never sent.
                        live.deferred = None;
                        // The next message can still come behind the rest.
                        if !live.is_changing() {
                            live.refused.clear();
                        }
                        return live.mapper().end_local(&cancelled.turn_id, now_ms());
                    }
                    if live.mapper().active_turn_id() != Some(cancelled.turn_id.as_str()) {
                        return Vec::new();
                    }
                    // A steer split leaves the agent on the prompt it started
                    // first, whose answer carries that turn's id.
                    // A turn the agent started by itself has no prompt to settle.
                    live.cancelled = live.mapper().active_prompt_id().map(str::to_owned);
                    live.root.heard = Some(Instant::now());
                    live.mapper().end_local(&cancelled.turn_id, now_ms())
                });
                self.publish(context.dispatcher, context.session, actions);
                self.settle_cursors(context.dispatcher, context.session);
                self.watch_quiet(context.session, None, self.quiet_after);
                // First: one that reads nothing more can hold up the next step.
                let prompt = self.with(context.session, |live| live.cancelled.clone());
                if let Some(prompt) = prompt {
                    let overdue = ProviderEvent::Notification {
                        session_id: context.session.clone(),
                        method: CANCEL_OVERDUE_METHOD.to_owned(),
                        params: json!({"turnId": prompt}),
                    };
                    self.send_after(self.cancel_timeout, overdue);
                }
                let stop = context
                    .provider
                    .notify(context.session, "session/cancel", json!({}));
                let stopped = tokio::time::timeout(self.cancel_timeout, stop).await;
                if let Err(error) = stopped.unwrap_or_else(|_| {
                    let why = "it takes no messages".to_owned();
                    Err(crate::AgentHostError::Provider(why))
                }) {
                    undelivered(context.session, "a stop", &error);
                }
                self.sync_background(context.dispatcher, context.session);
            }
            StateAction::ChatToolCallConfirmed(confirmed) => {
                self.confirm(
                    &context,
                    channel,
                    &confirmed.turn_id,
                    &confirmed.tool_call_id,
                    confirmed.approved,
                    confirmed.selected_option_id.as_deref(),
                )
                .await;
            }
            StateAction::ChatInputCompleted(completed) => {
                let response = serde_json::to_value(completed.response).unwrap_or_default();
                let answers = completed
                    .answers
                    .as_ref()
                    .and_then(|answers| serde_json::to_value(answers).ok())
                    .and_then(|answers| answers.as_object().cloned());
                self.answer_form(&context, channel, &completed.request_id, &response, answers)
                    .await;
            }
            StateAction::ChatToolCallComplete(_) | StateAction::ChatToolCallResultConfirmed(_) => {
                self.settle_client_tools(&context).await;
            }
            StateAction::SessionConfigChanged(change) => {
                self.change_config(&context, &change.config).await;
            }
            StateAction::ChatPendingMessageSet(pending)
                if pending.kind == PendingMessageKind::Steering =>
            {
                let message = serde_json::to_value(&pending.message).unwrap_or_default();
                if self
                    .recall_steer(&context, channel, &pending.id, &message)
                    .await
                {
                    self.steer(&context, channel, &pending.id, &message).await;
                }
            }
            // ACP cannot take one back.
            StateAction::ChatPendingMessageRemoved(removed)
                if removed.kind == PendingMessageKind::Steering
                    && self.with(context.session, |live| {
                        live.steering.contains_key(&removed.id)
                    }) =>
            {
                pass_through(
                    context.dispatcher,
                    context.session,
                    json!({"method": "chat/pendingMessageRemoved", "pendingId": removed.id,
                        "error": "the agent already has this message"}),
                );
            }
            _ => {}
        }
    }

    async fn rewind(
        &self,
        context: MapContext<'_, P>,
        rewind: Rewind,
        attached: Result<(), String>,
    ) {
        self.ask_rewind(&context, rewind, attached).await;
    }

    fn session_disposed(&self, session: &SessionId) {
        self.lock().remove(session);
    }

    fn session_detached(&self, dispatcher: &Dispatcher, session: &SessionId) -> Map<String, Value> {
        // The closed adapter answers nothing it was asked, so no cancel,
        // deferred turn or question waits on it.
        self.stop(dispatcher, session);
        let goes_back = dispatcher.is_rewinding(&dispatcher.session_uri(session));
        self.lock()
            .get_mut(session)
            .map(|live| {
                if goes_back && live.cursors_before.is_none() {
                    live.cursors_before = Some(live.cursors.clone());
                }
                live.lost.clone()
            })
            .unwrap_or_default()
    }

    fn settings_kept(&self, session: &SessionId, settings: &Map<String, Value>) {
        self.with(session, |live| {
            live.lost.retain(|key, _| !settings.contains_key(key));
        });
    }

    fn turn_failed(&self, session: &SessionId, turn_id: &str) {
        self.with(session, |live| {
            live.root.drop_turn(turn_id);
            live.mapper().forget(turn_id, now_ms());
            live.refused_turn.take_if(|(refused, _)| refused == turn_id);
        });
    }

    async fn caught_up(&self, session: &SessionId) -> bool {
        let id = uuid::Uuid::new_v4().to_string();
        let (seen, on_seen) = oneshot::channel();
        let waiting = || self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting().insert(id.clone(), seen);
        let behind = ProviderEvent::Notification {
            session_id: session.clone(),
            method: CAUGHT_UP_METHOD.to_owned(),
            params: json!({"id": id}),
        };
        let wait = async {
            if self.events.send(behind).await.is_ok() {
                drop(on_seen.await);
            }
        };
        let caught_up = tokio::time::timeout(CAUGHT_UP_TIMEOUT, wait).await.is_ok();
        if !caught_up {
            tracing::warn!(surface = "agent_host", %session, "agent events are far behind");
        }
        waiting().remove(&id);
        caught_up
    }

    fn session_attached(&self, session: &SessionId, mut result: Value) -> Value {
        self.with(session, |live| {
            live.attached = true;
            // The host has them from `session_detached` and sets them now.
            live.lost.clear();
            if let Some(options) = live.early_options.take() {
                if !result.is_object() {
                    result = json!({});
                }
                result["configOptions"] = options;
            }
            live.names.listed(&result);
            if let Some(mode) = live.early_mode.take() {
                config::set_mode(&mut result, mode);
            }
            live.config = config::values(&result);
        });
        result
    }

    fn is_working(&self, session: &SessionId) -> bool {
        self.lock()
            .get_mut(session)
            .is_some_and(|live| live.deferred.is_some() || live.mapper().active_turn_id().is_some())
    }

    fn is_on_turn(&self, session: &SessionId, turn: &str) -> bool {
        self.lock().get_mut(session).is_some_and(|live| {
            live.cancelled.as_deref() != Some(turn)
                && live.mapper().active_origin_id() == Some(turn)
        })
    }

    fn confirmed(&self, session: &SessionId) -> Map<String, Value> {
        self.with(session, |live| live.config.clone())
    }

    fn completions(&self, session: &SessionId, input: &str, offset: usize) -> Vec<CompletionItem> {
        self.lock()
            .get(session)
            .map(|live| offers::completions(&live.commands, input, offset))
            .unwrap_or_default()
    }

    async fn apply_config(
        &self,
        context: MapContext<'_, P>,
        config: &Map<String, Value>,
    ) -> Vec<Unset> {
        // One limit for them all: Stop and every other action wait behind this.
        let deadline = Instant::now() + self.config_timeout;
        let mut lost: Vec<(String, Unsettled)> = Vec::new();
        let mut set = Vec::new();
        let mut waiting = in_order(config);
        // Twice, since one setting can bring another or reset it, as a model
        // does with its effort levels.
        for last in [false, true] {
            for (key, value) in std::mem::take(&mut waiting) {
                match self.set_now(&context, &key, &value, deadline).await {
                    Ok(()) => set.push((key, value)),
                    Err(why) if why.how == How::NotListed && !last => waiting.push((key, value)),
                    Err(why) => lost.push((key, why)),
                }
            }
            let kept = self.with(context.session, |live| live.config.clone());
            let (stayed, moved): (Vec<_>, Vec<_>) = std::mem::take(&mut set)
                .into_iter()
                .partition(|(key, value)| kept.get(key) == Some(value));
            set = stayed;
            if last {
                lost.extend(moved.into_iter().map(|(key, _)| {
                    let now = kept.get(&key);
                    let how = if now.is_some() {
                        How::Refused
                    } else {
                        How::NotListed
                    };
                    let why = Unsettled::new(how, set_instead(now));
                    (key, why)
                }));
            } else {
                waiting.extend(moved);
                waiting.sort_by_key(|(key, _)| key == config::MODE_KEY);
            }
        }
        // First the ones it was asked and did not answer. One it does not list
        // may only be missing because of those, so that is no refusal then.
        lost.sort_by_key(|(_, why)| why.how != How::NoAnswer);
        let answered = lost.iter().all(|(_, why)| why.how != How::NoAnswer);
        lost.into_iter()
            .map(|(key, Unsettled { how, why })| Unset {
                key,
                why,
                refused: match how {
                    How::NotListed => answered,
                    How::Refused => true,
                    How::NoAnswer => false,
                },
            })
            .collect()
    }

    async fn provider_event(&self, context: MapContext<'_, P>, mut event: ProviderEvent) {
        let (dispatcher, session) = (context.dispatcher, context.session);
        if let ProviderEvent::Notification { params, .. } | ProviderEvent::Request { params, .. } =
            &mut event
        {
            turns::show_servers(params);
            self.show_whole_paths(dispatcher, session, params);
        }
        let uri = dispatcher.session_uri(session);
        if let ProviderEvent::Notification { method, params, .. } = &event
            && method == CAUGHT_UP_METHOD
            && let Some(id) = text(params, "id")
        {
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(waiting) = waiting.remove(id) {
                // One that waits no more needs no answer.
                let _late = waiting.send(());
            }
        }
        if dispatcher.has_session(&uri) {
            self.take_event(&context, event).await;
        }
        if !dispatcher.has_session(&uri) {
            // Disposed, maybe just now: nothing is left to tell, or to keep.
            self.lock().remove(session);
        }
    }
}

/// Whether two tellings of a chat say the same. Each names its turns its own
/// way. A chat only grows, by a turn or at the end of its last one.
fn alike(one: &[ahp_types::state::Turn], other: &[ahp_types::state::Turn]) -> bool {
    let said = |turn: &ahp_types::state::Turn| {
        let last = match turn.response_parts.last() {
            Some(ResponsePart::Markdown(part)) => Some(part.content.clone()),
            _ => None,
        };
        (turn.message.text.clone(), turn.response_parts.len(), last)
    };
    one.iter().map(said).eq(other.iter().map(said))
}

impl AcpMapper {
    async fn take_event<P>(&self, context: &MapContext<'_, P>, event: ProviderEvent)
    where
        P: ProviderRuntime + Clone + 'static,
    {
        let (dispatcher, session) = (context.dispatcher, context.session);
        match event {
            ProviderEvent::Notification { method, params, .. } => match method.as_str() {
                HISTORY_STARTED_METHOD => self.with(session, |live| {
                    let mut begun = History::new(ChatMapper::new(true));
                    begun.unopened = field(&params, "unopened") == &json!(true);
                    let cursors = std::mem::take(&mut live.cursors);
                    if live.root.history.replace(begun).is_none() {
                        live.replaced_cursors = cursors;
                    } else {
                        // Also what the first one said of its subagents.
                        live.children = live.children.stopped();
                    }
                }),
                CANCEL_OVERDUE_METHOD => {
                    self.cancel_overdue(context, text(&params, "turnId"));
                }
                HUNG_CLOSED_METHOD => {
                    self.hung_closed(session, field(&params, "closed") == &json!(true));
                }
                QUIET_METHOD => self.end_quiet(dispatcher, session, text(&params, "child")),
                HISTORY_LOADED_METHOD => {
                    let failed = params.get("failed").and_then(Value::as_bool) == Some(true);
                    self.finish_history(dispatcher, session, failed);
                    let held = self.with(session, |live| std::mem::take(&mut live.held_requests));
                    if failed {
                        // Its session may never have opened, but a fork goes on
                        // without the history.
                        for request in held {
                            self.answer_unshown(context, request, false).await;
                        }
                    } else {
                        self.ask_next(context, held).await;
                    }
                    self.send_rewind(context.provider, dispatcher, session)
                        .await;
                }
                // Answered already, whether or not the session is still there.
                CAUGHT_UP_METHOD => {}
                REWIND_DUE_METHOD => {
                    self.send_rewind(context.provider, dispatcher, session)
                        .await
                }
                PROMPT_TAKEN_METHOD => {
                    if let (Some(message), Some(turn)) =
                        (text(&params, "messageId"), text(&params, "turnId"))
                    {
                        self.with(session, |live| live.mapper().prompt_taken(message, turn));
                        self.settle_cursors(dispatcher, session);
                    }
                }
                PROMPT_RESULT_METHOD => {
                    self.prompt_result(context.provider, dispatcher, session, &params)
                        .await;
                }
                REWIND_RESULT_METHOD => {
                    self.rewind_result(context.provider, dispatcher, session, &params)
                        .await;
                }
                STEER_RESULT_METHOD => self.steer_result(dispatcher, session, &params),
                CONFIG_RESULT_METHOD => {
                    self.config_result(context.provider, dispatcher, session, &params)
                        .await;
                }
                "session/update" => {
                    self.session_update(dispatcher, session, &params);
                    self.tell_went_back(context.provider, dispatcher, session);
                }
                // Null once the process has another owner too.
                AUTH_STATUS_METHOD => {
                    let status = Some(params).filter(|status| !status.is_null());
                    set_meta(dispatcher, session, AUTH_KEY, status);
                }
                QUOTA_STATUS_METHOD => {
                    let status = Some(params).filter(|status| !status.is_null());
                    set_meta(dispatcher, session, QUOTA_KEY, status);
                }
                OFFERS_METHOD => {
                    let offers = params.get("offers").cloned();
                    set_meta(dispatcher, session, OFFERS_KEY, offers);
                }
                // Only once this session has asked: the login of a process
                // whose sessions bring their own says nothing of them.
                "auth/status_update" if has_meta(dispatcher, session, AUTH_KEY) => {
                    set_meta(dispatcher, session, AUTH_KEY, Some(params));
                }
                "quota/status_update" if has_meta(dispatcher, session, QUOTA_KEY) => {
                    set_meta(dispatcher, session, QUOTA_KEY, Some(params));
                }
                _ => {
                    if method == AGENT_STATE_METHOD {
                        self.agent_state(dispatcher, session, &params);
                        self.sync_background(dispatcher, session);
                        return;
                    }
                    let settled =
                        text(&params, "method").filter(|_| method == REQUEST_SETTLED_METHOD);
                    if settled == Some(MESSAGE_METHOD) {
                        let id = field(&params, "requestId");
                        self.client_tool_withdrawn(dispatcher, session, id);
                        return;
                    }
                    if params.get("withdrawn").is_some() && method == REQUEST_SETTLED_METHOD {
                        self.request_withdrawn(dispatcher, session, field(&params, "requestId"));
                    }
                    if method == REQUEST_SETTLED_METHOD {
                        let id = field(&params, "requestId");
                        let next = self.request_settled(dispatcher, session, id);
                        self.ask_next(context, next).await;
                    }
                    pass_through(
                        dispatcher,
                        session,
                        json!({"method": method, "params": params}),
                    );
                }
            },
            ProviderEvent::Request {
                request_id,
                method,
                params,
                ..
            } => {
                self.agent_request(context, request_id, method, params)
                    .await;
            }
            ProviderEvent::Exited { reason, .. } => {
                // The host ends the running turn; a resumed adapter starts over.
                self.stop(dispatcher, session);
                pass_through(dispatcher, session, json!({"exited": reason}));
            }
        }
        // The turn that called one may have ended.
        self.settle_client_tools(context).await;
        self.sync_background(dispatcher, session);
    }
}

/// Log that the agent did not get what a client sent it. One that is not running
/// needs it no more.
fn undelivered(session: &SessionId, what: &str, error: &crate::AgentHostError) {
    use crate::AgentHostError::{NotFound, ProviderExited};
    if matches!(error, NotFound(_) | ProviderExited(_)) {
        tracing::debug!(surface = "agent_host", %session, what, %error, "not delivered");
        return;
    }
    tracing::warn!(
        surface = "agent_host",
        %session,
        what,
        kind = error.kind(),
        %error,
        "the agent did not get what a client sent it"
    );
}

/// Run `work` on a task of its own and return once it has been polled, which
/// queues the frame it writes to the adapter first: what the caller writes next
/// follows it, and an adapter that takes no more holds up only `work`.
async fn run_apart(work: impl Future<Output = ()> + Send + 'static) {
    let (queued, on_queue) = oneshot::channel();
    tokio::spawn(async move {
        tokio::pin!(work);
        let mut queued = Some(queued);
        std::future::poll_fn(|cx| {
            let poll = work.as_mut().poll(cx);
            if let Some(queued) = queued.take() {
                queued.send(()).ok();
            }
            poll
        })
        .await;
    });
    drop(on_queue.await);
}

fn scratch_chat() -> ChatState {
    serde_json::from_value(json!({
        "resource": "ahp-chat:/history",
        "title": "",
        "status": 1,
        "modifiedAt": turns::iso(now_ms()),
        "turns": [],
    }))
    .expect("chat state literal")
}

#[cfg(test)]
mod tests;
