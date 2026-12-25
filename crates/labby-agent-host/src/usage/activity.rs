//! How the turns of every chat go: how long they take, how they end, what
//! tools they call, and what happens to their agents.
//!
//! The host tells when something starts and ends. `Recorder` turns that into
//! one row for each turn and one for each thing that happened to an agent, and
//! they are saved with the token use, in the same file and the same way.
//!
//! Only counts, times, ids and the names of tools are kept. Why a turn failed
//! is one of a fixed list of reasons ([`Reason`]), never the agent's own text,
//! which can repeat what it was sent.

pub(super) mod report;
pub(super) mod store;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use super::MAX_ROWS;
use crate::{AccountId, OwnerId, ProviderKind};

/// Ended turns kept in memory, for one that goes on after an error.
const MAX_ENDED: usize = 1_000;
/// Tools told apart in one turn. The rest count together as [`OTHER_TOOLS`].
const MAX_TOOLS: usize = 64;
/// Longest name of a tool that is kept, in bytes.
const MAX_NAME: usize = 200;
/// A tool without a name of its own: its title can hold a command or a file.
const UNNAMED_TOOL: &str = "(unnamed)";
const OTHER_TOOLS: &str = "(other)";
/// An agent that says again and again that it is at a limit counts once.
const SAME_LIMIT_MS: i64 = 60 * 1000;

/// Declares an enum whose values have one name in the API and in the store.
macro_rules! named {
    ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $value:ident = $text:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($(#[$doc])* $value,)+ }

        impl $name {
            /// Every one.
            pub const ALL: &[Self] = &[$(Self::$value,)+];

            /// Its name in the API.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$value => $text,)+ }
            }

            /// The one that `name` names.
            #[must_use]
            pub fn parse(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|one| one.as_str() == name)
            }
        }
    };
}

named! {
    /// Where a turn stands.
    TurnOutcome {
        /// It runs now, or waits for a person.
        Running = "running",
        /// The agent finished it.
        Complete = "complete",
        /// A person stopped it.
        Cancelled = "cancelled",
        /// It ended in an error.
        Failed = "failed",
        /// Labby stopped before it ended.
        Interrupted = "interrupted",
    }
}

named! {
    /// Why something failed, as far as Labby can tell.
    Reason {
        /// The account's plan or the provider's rate had no room.
        Limit = "limit",
        /// The account has to be signed in to again.
        SignIn = "sign_in",
        /// The provider was overloaded or failed.
        ProviderDown = "provider_down",
        /// The provider could not be reached, or did not answer in time.
        Network = "network",
        /// The chat was too long for the model.
        ContextFull = "context_full",
        /// Another process had the agent's session open.
        InUseElsewhere = "in_use_elsewhere",
        /// The agent's process ended.
        AgentExited = "agent_exited",
        /// The agent did not start.
        AgentNotStarted = "agent_not_started",
        /// As many agents ran as Labby allows.
        TooManyAgents = "too_many_agents",
        /// Labby stopped or started again.
        LabbyStopped = "labby_stopped",
        /// Something else.
        Other = "other",
    }
}

named! {
    /// What happened to a chat's agent.
    EventKind {
        /// It started for the first time.
        Started = "started",
        /// It started again for a chat that had one before.
        StartedAgain = "started_again",
        /// It did not start.
        StartFailed = "start_failed",
        /// It failed to start so often that Labby leaves it alone for a while.
        SetAside = "set_aside",
        /// Its process ended by itself.
        Exited = "exited",
        /// Its account reached a limit.
        AtLimit = "at_limit",
        /// The chat moved to another account.
        AccountMoved = "account_moved",
        /// The chat could not move to another account.
        AccountMoveFailed = "account_move_failed",
        /// Records that were lost because saving failed for too long.
        Lost = "lost",
    }
}

impl EventKind {
    /// Whether it is something that went wrong.
    #[must_use]
    pub const fn is_problem(self) -> bool {
        matches!(
            self,
            Self::StartFailed
                | Self::SetAside
                | Self::Exited
                | Self::AtLimit
                | Self::AccountMoveFailed
        )
    }
}

impl Reason {
    /// The reason that an error of the type `kind` with the text `said` gives.
    /// The text is only looked at.
    pub(crate) fn of(kind: &str, said: &str) -> Self {
        match kind {
            "heldElsewhere" => return Self::InUseElsewhere,
            "hostStopped" | "hostRestarted" => return Self::LabbyStopped,
            "providerExited" => return Self::AgentExited,
            _ => {}
        }
        let said = said.to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|word| said.contains(word));
        // From the most telling words to the least.
        if has(&["agents are running, the limit"]) {
            Self::TooManyAgents
        } else if has(&[
            "prompt is too long",
            "context window",
            "context length",
            "context_length",
            "maximum context",
            "too many tokens",
        ]) {
            Self::ContextFull
        } else if has(&[
            "rate limit",
            "rate_limit",
            "ratelimit",
            "usage limit",
            "usage_limit",
            "session limit",
            "weekly limit",
            "limit reached",
            "reached its limit",
            "hit your limit",
            "quota",
            "too many requests",
            "credit balance",
        ]) || has_number(&said, "429")
        {
            Self::Limit
        } else if has(&[
            "sign in",
            "signed in",
            "signed out",
            "log in",
            "logged in",
            "/login",
            "login",
            "authenticat",
            "unauthorized",
            "oauth",
            "api key",
            "credentials",
        ]) || has_number(&said, "401")
        {
            Self::SignIn
        } else if has(&[
            "overloaded",
            "internal server error",
            "bad gateway",
            "service unavailable",
            "at capacity",
            "high demand",
        ]) || ["500", "502", "503", "529"]
            .iter()
            .any(|code| has_number(&said, code))
        {
            Self::ProviderDown
        } else if has(&[
            "network",
            "timed out",
            "timeout",
            "too long to answer",
            "connection",
            "econnre",
            "enotfound",
            "dns",
            "fetch failed",
            "stream disconnected",
            "unreachable",
        ]) {
            Self::Network
        } else if has(&["exited"]) {
            Self::AgentExited
        } else if kind == "providerUnavailable" || kind == "restartFailed" {
            Self::AgentNotStarted
        } else {
            Self::Other
        }
    }
}

/// Whether `text` has `number` standing by itself, not as a part of an id.
fn has_number(text: &str, number: &str) -> bool {
    text.match_indices(number).any(|(at, _)| {
        let part = |c: char| c.is_alphanumeric() || c == '-' || c == '.';
        !text[..at].ends_with(part)
            && !text[at + number.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '-')
    })
}

/// Whose turn something is about.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spot<'a> {
    pub(crate) owner: &'a OwnerId,
    pub(crate) provider: ProviderKind,
    pub(crate) account: Option<&'a AccountId>,
    /// The session people see.
    pub(crate) session: &'a str,
    /// The one its agent runs in, which token use is recorded under. Another
    /// one for a further chat of a session.
    pub(crate) agent_session: &'a str,
}

/// What happened in a chat.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Step<'a> {
    /// A turn started. `again` when it goes on after an error.
    Started {
        turn: &'a str,
        subagent: bool,
        model: Option<&'a str>,
        again: bool,
    },
    Ended {
        turn: &'a str,
        how: TurnOutcome,
        why: Option<Reason>,
    },
    ToolStarted {
        call: &'a str,
        /// `None` when it has no name of its own.
        name: Option<&'a str>,
    },
    /// A person let it run.
    ToolAllowed {
        call: &'a str,
    },
    ToolDenied {
        call: &'a str,
    },
    ToolEnded {
        call: &'a str,
        ok: bool,
    },
}

/// What one tool did in a turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ToolUse {
    pub(super) calls: i64,
    pub(super) failed: i64,
    pub(super) denied: i64,
    pub(super) ms: i64,
}

/// One turn, as it is saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct TurnRow {
    pub(super) id: i64,
    pub(super) rev: i64,
    pub(super) owner: String,
    pub(super) session: String,
    pub(super) agent_session: String,
    pub(super) turn: String,
    pub(super) subagent: bool,
    pub(super) provider: String,
    pub(super) account: Option<String>,
    pub(super) model: Option<String>,
    pub(super) started_ms: i64,
    pub(super) ended_ms: Option<i64>,
    pub(super) state: TurnOutcome,
    /// Why it failed last, also when it went on and finished.
    pub(super) reason: Option<Reason>,
    /// How often it went on after an error.
    pub(super) resumed: i64,
    /// How long it ran, waiting included, but not the time between an error
    /// and its going on.
    pub(super) ran_ms: i64,
    /// How long it waited for a person.
    pub(super) waited_ms: i64,
    /// How often it did.
    pub(super) questions: i64,
    pub(super) tools: BTreeMap<String, ToolUse>,
}

/// One thing that happened to an agent, as it is saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct EventRow {
    pub(super) id: i64,
    pub(super) at_ms: i64,
    pub(super) owner: String,
    pub(super) session: Option<String>,
    pub(super) provider: Option<String>,
    pub(super) account: Option<String>,
    pub(super) kind: EventKind,
    pub(super) reason: Option<Reason>,
    /// Where a chat moved to.
    pub(super) to_account: Option<String>,
    /// How long a start took, how long an agent is left alone, or how many
    /// records were lost.
    pub(super) amount: Option<i64>,
}

/// What waits to be saved.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Batch {
    pub(super) turns: Vec<TurnRow>,
    pub(super) events: Vec<EventRow>,
}

impl Batch {
    pub(super) fn is_empty(&self) -> bool {
        self.turns.is_empty() && self.events.is_empty()
    }
}

/// What happened to an agent, before it is a row.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Event<'a> {
    pub(crate) kind: EventKind,
    pub(crate) reason: Option<Reason>,
    pub(crate) to_account: Option<&'a AccountId>,
    pub(crate) amount: Option<i64>,
}

impl Event<'_> {
    pub(crate) const fn new(kind: EventKind) -> Self {
        Self {
            kind,
            reason: None,
            to_account: None,
            amount: None,
        }
    }
}

/// The turn that runs in a chat.
struct Open {
    id: i64,
    /// Since when it runs, since its last error if it had one.
    since: i64,
    waiting_since: Option<i64>,
    /// The tools that run, by the id of their call.
    calls: HashMap<String, Call>,
}

struct Call {
    tool: String,
    since: i64,
    /// How long the turn had waited for people when it began.
    waited: i64,
}

/// A tool that runs now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunningTool {
    pub(crate) name: String,
    pub(crate) since_ms: i64,
}

/// What a chat does now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenTurn {
    pub(crate) started_ms: i64,
    pub(crate) waiting_since_ms: Option<i64>,
    /// The one that runs longest.
    pub(crate) tool: Option<RunningTool>,
}

#[derive(Default)]
pub(super) struct Recorder {
    rows: HashMap<i64, TurnRow>,
    open: HashMap<String, Open>,
    /// The newest turn of each chat that is still in memory.
    last: HashMap<String, i64>,
    /// Ended turns with their chat, oldest first.
    ended: VecDeque<(String, i64)>,
    dirty: HashSet<i64>,
    events: VecDeque<EventRow>,
    /// When each session and account last said it was at a limit.
    limits: HashMap<(String, Option<String>), i64>,
    /// Agents that are left alone for a while.
    alone: Vec<LeftAlone>,
}

/// An agent that kept failing to start and is not started for a while.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeftAlone {
    pub(crate) owner: String,
    pub(crate) provider: String,
    pub(crate) account: Option<String>,
    pub(crate) until_ms: i64,
    pub(crate) reason: Option<Reason>,
}

fn new_id() -> i64 {
    let bytes = *uuid::Uuid::new_v4().as_bytes();
    let mut last = [0; 8];
    last.copy_from_slice(&bytes[8..]);
    i64::from_be_bytes(last) & i64::MAX
}

/// The name a tool counts under.
fn tool_name(name: Option<&str>) -> &str {
    let odd = |c: char| c.is_whitespace() || c.is_control();
    // A name with spaces is a title, which can hold a command or a file.
    name.filter(|name| {
        !name.is_empty()
            && name.len() <= MAX_NAME
            && !name.contains(odd)
            && !name.contains(['/', '\\'])
    })
    .unwrap_or(UNNAMED_TOOL)
}

impl Recorder {
    /// Something happened in `chat`. `waits` is whether the chat now waits for
    /// a person.
    pub(super) fn step(
        &mut self,
        at: &Spot<'_>,
        chat: &str,
        step: Option<Step<'_>>,
        waits: bool,
        now: i64,
    ) {
        match step {
            Some(Step::Started {
                turn,
                subagent,
                model,
                again,
            }) => self.start(at, chat, (turn, subagent, model, again), now),
            Some(Step::Ended { turn, how, why }) => {
                self.end(chat, Some(turn), how, why, now);
                return;
            }
            Some(Step::ToolStarted { call, name }) => self.tool_starts(chat, call, name, now),
            Some(Step::ToolAllowed { call }) => self.tool_allowed(chat, call, now),
            Some(Step::ToolDenied { call }) => self.tool_ends(chat, call, None, now),
            Some(Step::ToolEnded { call, ok }) => self.tool_ends(chat, call, Some(ok), now),
            None => {}
        }
        self.waits(chat, waits, now);
    }

    fn start(
        &mut self,
        at: &Spot<'_>,
        chat: &str,
        (turn, subagent, model, again): (&str, bool, Option<&str>, bool),
        now: i64,
    ) {
        let last = self.last.get(chat).copied();
        let same = last.filter(|id| self.rows.get(id).is_some_and(|row| row.turn == turn));
        if let Some(id) = same {
            if self.open.contains_key(chat) {
                return;
            }
            // It goes on after an error, or the agent refused to be cut off.
            self.ended.retain(|(_, ended)| *ended != id);
            self.change(id, |row| {
                row.state = TurnOutcome::Running;
                row.ended_ms = None;
                row.resumed += i64::from(again);
                row.account = at.account.map(|account| account.as_str().to_owned());
            });
            self.opened(chat, id, now);
            return;
        }
        // A chat runs one turn at a time.
        self.end(chat, None, TurnOutcome::Complete, None, now);
        let id = new_id();
        self.rows.insert(
            id,
            TurnRow {
                id,
                rev: 0,
                owner: at.owner.as_str().to_owned(),
                session: at.session.to_owned(),
                agent_session: at.agent_session.to_owned(),
                turn: turn.chars().take(MAX_NAME).collect(),
                subagent,
                provider: at.provider.as_str().to_owned(),
                account: at.account.map(|account| account.as_str().to_owned()),
                model: (model.filter(|model| {
                    // One with a space is no name of a model.
                    let odd = |c: char| c.is_whitespace() || c.is_control();
                    !model.is_empty() && model.len() <= MAX_NAME && !model.contains(odd)
                }))
                .map(str::to_owned),
                started_ms: now,
                ended_ms: None,
                state: TurnOutcome::Running,
                reason: None,
                resumed: i64::from(again),
                ran_ms: 0,
                waited_ms: 0,
                questions: 0,
                tools: BTreeMap::new(),
            },
        );
        self.last.insert(chat.to_owned(), id);
        self.opened(chat, id, now);
        self.change(id, |_| {});
        self.make_room(now);
    }

    fn opened(&mut self, chat: &str, id: i64, now: i64) {
        let open = Open {
            id,
            since: now,
            waiting_since: None,
            calls: HashMap::new(),
        };
        self.open.insert(chat.to_owned(), open);
    }

    fn change(&mut self, id: i64, change: impl FnOnce(&mut TurnRow)) {
        if let Some(row) = self.rows.get_mut(&id) {
            change(row);
            row.rev += 1;
            self.dirty.insert(id);
        }
    }

    fn end(
        &mut self,
        chat: &str,
        turn: Option<&str>,
        how: TurnOutcome,
        why: Option<Reason>,
        now: i64,
    ) {
        let is_it = |id: i64| {
            turn.is_none_or(|turn| self.rows.get(&id).is_some_and(|row| row.turn == turn))
        };
        let Some(open) = self.open.get(chat).filter(|open| is_it(open.id)) else {
            // One that failed before anybody told that it started has nothing
            // to add.
            return;
        };
        let id = open.id;
        self.waits(chat, false, now);
        let Some(open) = self.open.remove(chat) else {
            return;
        };
        let waited = self.rows.get(&id).map_or(0, |row| row.waited_ms);
        self.change(id, |row| {
            row.state = how;
            row.reason = why.or(row.reason);
            row.ended_ms = Some(now);
            row.ran_ms += (now - open.since).max(0);
            // What still ran has no result, but it ran for this long.
            for call in open.calls.into_values() {
                let tool = row.tools.entry(call.tool).or_default();
                tool.ms += took(now, call.since, waited - call.waited);
            }
        });
        self.ended.push_back((chat.to_owned(), id));
        self.trim();
    }

    /// Note whether the turn of `chat` waits for a person.
    fn waits(&mut self, chat: &str, waits: bool, now: i64) {
        let Some(open) = self.open.get_mut(chat) else {
            return;
        };
        match (open.waiting_since, waits) {
            (None, true) => {
                open.waiting_since = Some(now);
                let id = open.id;
                self.change(id, |row| row.questions += 1);
            }
            (Some(since), false) => {
                open.waiting_since = None;
                let id = open.id;
                self.change(id, |row| row.waited_ms += (now - since).max(0));
            }
            _ => {}
        }
    }

    fn tool_starts(&mut self, chat: &str, call: &str, name: Option<&str>, now: i64) {
        let Some(open) = self.open.get_mut(chat) else {
            return;
        };
        if open.calls.contains_key(call) {
            return;
        }
        let Some(row) = self.rows.get(&open.id) else {
            return;
        };
        let mut tool = tool_name(name);
        if row.tools.len() >= MAX_TOOLS && !row.tools.contains_key(tool) {
            tool = OTHER_TOOLS;
        }
        let begun = Call {
            tool: tool.to_owned(),
            since: now,
            waited: row.waited_ms,
        };
        open.calls.insert(call.to_owned(), begun);
        let (id, tool) = (open.id, tool.to_owned());
        self.change(id, |row| row.tools.entry(tool).or_default().calls += 1);
    }

    /// The time a person took to answer is not the tool's.
    fn tool_allowed(&mut self, chat: &str, call: &str, now: i64) {
        self.add_wait(chat, now);
        if let Some(open) = self.open.get_mut(chat)
            && let Some(call) = open.calls.get_mut(call)
            && let Some(row) = self.rows.get(&open.id)
        {
            call.since = now;
            call.waited = row.waited_ms;
        }
    }

    /// `ok` is `None` for one a person did not allow.
    fn tool_ends(&mut self, chat: &str, call: &str, ok: Option<bool>, now: i64) {
        self.add_wait(chat, now);
        let Some(open) = self.open.get_mut(chat) else {
            return;
        };
        let Some(call) = open.calls.remove(call) else {
            return;
        };
        let id = open.id;
        self.change(id, |row| {
            let waited = row.waited_ms - call.waited;
            let tool = row.tools.entry(call.tool).or_default();
            match ok {
                None => tool.denied += 1,
                Some(ok) => {
                    tool.failed += i64::from(!ok);
                    tool.ms += took(now, call.since, waited);
                }
            }
        });
    }

    /// Add what the turn has waited until now, so that a tool that ends while
    /// the chat still waits for another one is not given that time.
    fn add_wait(&mut self, chat: &str, now: i64) {
        let Some(open) = self.open.get_mut(chat) else {
            return;
        };
        let Some(since) = open.waiting_since.as_mut() else {
            return;
        };
        let waited = (now - *since).max(0);
        *since = now;
        let id = open.id;
        self.change(id, |row| row.waited_ms += waited);
    }

    pub(super) fn event(&mut self, at: &Spot<'_>, event: Event<'_>, now: i64) {
        let account = at.account.map(|account| account.as_str().to_owned());
        if event.kind == EventKind::AtLimit {
            let key = (at.session.to_owned(), account.clone());
            self.limits
                .retain(|_, at| (now - *at).abs() < SAME_LIMIT_MS);
            if self.limits.insert(key, now).is_some() {
                return;
            }
        }
        let provider = at.provider.as_str();
        let is_it = |one: &LeftAlone| {
            one.owner == at.owner.as_str() && one.provider == provider && one.account == account
        };
        self.alone.retain(|one| one.until_ms > now);
        match event.kind {
            EventKind::Started | EventKind::StartedAgain => self.alone.retain(|one| !is_it(one)),
            // A message sent meanwhile does not try it again.
            EventKind::SetAside if self.alone.iter().any(is_it) => return,
            EventKind::SetAside => self.alone.push(LeftAlone {
                owner: at.owner.as_str().to_owned(),
                provider: provider.to_owned(),
                account: account.clone(),
                until_ms: now + event.amount.unwrap_or(0),
                reason: event.reason,
            }),
            _ => {}
        }
        self.events.push_back(EventRow {
            id: new_id(),
            at_ms: now,
            owner: at.owner.as_str().to_owned(),
            session: Some(at.session.to_owned()),
            provider: Some(at.provider.as_str().to_owned()),
            account,
            kind: event.kind,
            reason: event.reason,
            to_account: event.to_account.map(|to| to.as_str().to_owned()),
            amount: event.amount,
        });
        self.make_room(now);
    }

    /// The agents that are left alone now.
    pub(super) fn left_alone(&self, now: i64) -> Vec<LeftAlone> {
        let alone = self.alone.iter().filter(|one| one.until_ms > now);
        alone.cloned().collect()
    }

    /// What each chat that is busy does.
    pub(super) fn open_turns(&self) -> HashMap<String, OpenTurn> {
        let open = self.open.iter().filter_map(|(chat, open)| {
            let row = self.rows.get(&open.id)?;
            let tool = open.calls.values().min_by_key(|call| call.since);
            let turn = OpenTurn {
                started_ms: row.started_ms,
                waiting_since_ms: open.waiting_since,
                tool: tool.map(|call| RunningTool {
                    name: call.tool.clone(),
                    since_ms: call.since,
                }),
            };
            Some((chat.clone(), turn))
        });
        open.collect()
    }

    // ── Saving ─────────────────────────────────────────────────────────

    pub(super) fn batch(&self) -> Batch {
        Batch {
            turns: (self.dirty.iter())
                .filter_map(|id| self.rows.get(id))
                .cloned()
                .collect(),
            events: self.events.iter().cloned().collect(),
        }
    }

    pub(super) fn batch_is_empty(&self) -> bool {
        self.dirty.is_empty() && self.events.is_empty()
    }

    pub(super) fn waiting(&self) -> usize {
        self.dirty.len() + self.events.len()
    }

    /// `batch` is saved. What changed since then still waits.
    pub(super) fn saved(&mut self, batch: &Batch) {
        for row in &batch.turns {
            if self.rows.get(&row.id).is_none_or(|now| now.rev == row.rev) {
                self.dirty.remove(&row.id);
            }
        }
        let events = batch.events.iter();
        let saved: HashMap<_, _> = events.map(|event| (event.id, event.amount)).collect();
        // A count of lost records that grew meanwhile is saved again.
        self.events
            .retain(|event| saved.get(&event.id) != Some(&event.amount));
        self.trim();
    }

    /// Let go of ended turns that are saved, but for the newest.
    fn trim(&mut self) {
        while self.ended.len() > MAX_ENDED {
            let Some((chat, id)) = self.ended.pop_front() else {
                return;
            };
            if self.dirty.contains(&id) {
                self.ended.push_front((chat, id));
                return;
            }
            self.forget(&chat, id);
        }
    }

    fn forget(&mut self, chat: &str, id: i64) {
        self.rows.remove(&id);
        self.dirty.remove(&id);
        if self.last.get(chat) == Some(&id) {
            self.last.remove(chat);
        }
    }

    /// Saving has failed for so long that the oldest records have to go. How
    /// many went is kept.
    fn make_room(&mut self, now: i64) {
        while self.dirty.len() > MAX_ROWS {
            let Some((chat, id)) = self.ended.pop_front() else {
                break;
            };
            let owner = self.rows.get(&id).map(|row| row.owner.clone());
            self.forget(&chat, id);
            self.lost(owner, now);
        }
        while self.events.len() > MAX_ROWS {
            let first = self
                .events
                .iter()
                .position(|event| event.kind != EventKind::Lost);
            let Some(gone) = first.and_then(|at| self.events.remove(at)) else {
                break;
            };
            self.lost(Some(gone.owner), now);
        }
    }

    fn lost(&mut self, owner: Option<String>, now: i64) {
        let Some(owner) = owner else {
            return;
        };
        let known = |event: &&mut EventRow| event.kind == EventKind::Lost && event.owner == owner;
        if let Some(event) = self.events.iter_mut().find(known) {
            event.amount = Some(event.amount.unwrap_or(0) + 1);
            return;
        }
        self.events.push_back(EventRow {
            id: new_id(),
            at_ms: now,
            owner,
            session: None,
            provider: None,
            account: None,
            kind: EventKind::Lost,
            reason: None,
            to_account: None,
            amount: Some(1),
        });
    }
}

/// How long something took that began at `since`, without what was spent
/// waiting for a person.
fn took(now: i64, since: i64, waited: i64) -> i64 {
    (now - since - waited.max(0)).max(0)
}

#[cfg(test)]
mod tests;
