//! What the host tells [`crate::usage`] of how turns go, and what its sessions
//! do now.

use std::collections::{HashMap, HashSet};

use ahp_types::actions::StateAction;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{ChatEntry, Core, STATUS_ERROR, STATUS_INPUT_NEEDED};
use crate::OwnerId;
use crate::map::NOTICE_TURN;
use crate::usage::{Event, OpenTurn, Reason, Spot, Step, TurnOutcome};

/// The call that shows a plan is Labby's own, no tool of the agent's.
const PLAN: &str = "plan";
/// A turn without a sign of life for this long can be stuck.
const QUIET_MS: u64 = 10 * 60 * 1000;

/// What a session is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    /// It waits for a person's answer.
    Waiting,
    /// It works, but nothing came from its agent for ten minutes.
    Quiet,
    /// It works.
    Working,
    /// Its agent runs and has nothing to do.
    Idle,
}

/// A session whose agent runs, or that has a turn open.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveSession {
    /// The session's id.
    pub session: String,
    /// Whose it is.
    pub owner: String,
    /// Its title. Only for its owner to see.
    pub title: Option<String>,
    /// The agent.
    pub provider: String,
    /// Its account.
    pub account: Option<String>,
    /// What it is at.
    pub phase: SessionPhase,
    /// Its last turn ended in an error.
    pub failed: bool,
    /// When the turn that runs began.
    pub turn_started: Option<Timestamp>,
    /// Since when it waits for a person.
    pub waiting_since: Option<Timestamp>,
    /// How long ago something last came from its agent or a person.
    pub quiet_ms: u64,
    /// The tool that runs longest now.
    pub tool: Option<String>,
    /// Since when.
    pub tool_since: Option<Timestamp>,
    /// Subagents that work for it now.
    pub subagents: u64,
}

/// What the host does now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Live {
    /// Sessions, those a person has to look at first.
    pub sessions: Vec<LiveSession>,
    /// Agents that run on the whole installation.
    pub agents_running: u64,
    /// The most that may.
    pub agents_limit: u64,
    /// Agents that Labby does not start for a while.
    pub left_alone: Vec<AloneAgent>,
}

/// An agent that kept failing to start, so that Labby leaves it alone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AloneAgent {
    /// Whose session it was to start for.
    pub owner: String,
    /// The agent.
    pub provider: String,
    /// Its account.
    pub account: Option<String>,
    /// When Labby starts it again if somebody asks.
    pub until: Timestamp,
    /// Why it did not start, as [`Reason`] names it.
    pub reason: Option<String>,
}

impl Core {
    /// Tell the record of activity what `action` did in `chat`.
    pub(super) fn record_step(&self, chat: &str, action: &StateAction) {
        let Some(usage) = &self.usage else {
            return;
        };
        let step = match action {
            StateAction::ChatTurnStarted(start) => Some((&start.turn_id, false)),
            StateAction::ChatTurnResume(resume) => Some((&resume.turn_id, true)),
            // Text that streams in changes nothing here, and there is a lot.
            StateAction::ChatDelta(_)
            | StateAction::ChatReasoning(_)
            | StateAction::ChatToolCallDelta(_)
            | StateAction::ChatToolCallContentChanged(_)
            | StateAction::ChatResponsePart(_) => return,
            _ => None,
        };
        let Some(entry) = self.chats.get(chat) else {
            return;
        };
        let Some(own) = self.sessions.get(&entry.session) else {
            return;
        };
        let step = match step {
            Some((turn, _)) if turn.starts_with(NOTICE_TURN) => return,
            Some((turn, again)) => {
                let config = own.state.config.as_ref();
                Some(Step::Started {
                    turn,
                    subagent: own.state.default_chat.as_deref() != Some(chat),
                    model: config
                        .and_then(|config| config.values.get("model"))
                        .and_then(serde_json::Value::as_str),
                    again,
                })
            }
            None => step_of(action),
        };
        let waits = entry.state.status & STATUS_INPUT_NEEDED == STATUS_INPUT_NEEDED;
        self.at_spot(&entry.session, |at| usage.step(at, chat, step, waits));
    }

    /// Note something that happened to the agent of the session `uri`.
    pub(in crate::host) fn record_event(
        &self,
        uri: &str,
        account: Option<&crate::AccountId>,
        event: Event<'_>,
    ) {
        if let Some(usage) = &self.usage {
            self.at_spot(uri, |at| {
                let account = account.or(at.account);
                usage.event(&Spot { account, ..*at }, event);
            });
        }
    }

    fn at_spot(&self, uri: &str, tell: impl FnOnce(&Spot<'_>)) {
        let Some(own) = self.sessions.get(uri) else {
            return;
        };
        let shown = own.parent.as_ref();
        let shown = shown.and_then(|parent| self.sessions.get(parent));
        tell(&Spot {
            owner: &own.owner,
            provider: own.provider,
            account: (own.record.as_ref()).and_then(|record| record.account.as_ref()),
            session: shown.unwrap_or(own).id.as_str(),
            agent_session: own.id.as_str(),
        });
    }

    /// What the sessions of `owner`, or of everyone, do now.
    pub(in crate::host) fn live(&self, owner: Option<&OwnerId>) -> Live {
        let turns = self.usage.as_ref().map(crate::usage::Usage::open_turns);
        let turns = turns.unwrap_or_default();
        let busy = self.chats.values();
        let busy = busy.filter(|chat| chat.state.active_turn.is_some());
        let busy: HashSet<&str> = busy.map(|chat| chat.session.as_str()).collect();
        let mut sessions: HashMap<String, LiveSession> = HashMap::new();
        for (uri, entry) in &self.sessions {
            if owner.is_some_and(|owner| *owner != entry.owner) {
                continue;
            }
            if !entry.attached && !busy.contains(uri.as_str()) {
                continue;
            }
            let own = self.own_chats(uri);
            let chats: Vec<_> = (own.iter())
                .filter_map(|chat| Some((chat, self.chats.get(chat)?)))
                .collect();
            let shown = self.shown_in(uri);
            let Some(shown) = self.sessions.get(&shown) else {
                continue;
            };
            let quiet = entry.last_activity.elapsed().as_millis();
            let quiet_ms = u64::try_from(quiet).unwrap_or(u64::MAX);
            let title = Some(shown.state.title.clone()).filter(|title| !title.is_empty());
            let mut live = LiveSession {
                session: shown.id.as_str().to_owned(),
                owner: entry.owner.as_str().to_owned(),
                title,
                provider: entry.provider.as_str().to_owned(),
                account: (entry.record.as_ref())
                    .and_then(|record| record.account.as_ref())
                    .map(|account| account.as_str().to_owned()),
                phase: SessionPhase::Idle,
                failed: false,
                turn_started: None,
                waiting_since: None,
                quiet_ms,
                tool: None,
                tool_since: None,
                subagents: 0,
            };
            for (chat_uri, chat) in chats {
                let first = entry.state.default_chat.as_ref() == Some(chat_uri);
                live.see(chat, first, turns.get(chat_uri));
            }
            // A session with chats beside its first shows the one that needs
            // a person most.
            match sessions.get_mut(&live.session) {
                Some(known) => known.join(live),
                None => drop(sessions.insert(live.session.clone(), live)),
            }
        }
        let mut sessions: Vec<_> = sessions.into_values().collect();
        sessions.sort_by(|a, b| {
            let order = |one: &LiveSession| (one.phase, one.turn_started, one.quiet_ms);
            order(a)
                .cmp(&order(b))
                .then_with(|| a.session.cmp(&b.session))
        });
        let alone = self.usage.as_ref().map(crate::usage::Usage::left_alone);
        let alone = alone.into_iter().flatten();
        let left_alone = alone
            .filter(|one| owner.is_none_or(|owner| owner.as_str() == one.owner))
            .filter_map(|one| {
                Some(AloneAgent {
                    until: Timestamp::from_millisecond(one.until_ms).ok()?,
                    owner: one.owner,
                    provider: one.provider,
                    account: one.account,
                    reason: one.reason.map(|reason| reason.as_str().to_owned()),
                })
            })
            .collect();
        let count = |count: usize| u64::try_from(count).unwrap_or(u64::MAX);
        Live {
            sessions,
            agents_running: count(self.attached_count()),
            agents_limit: count(self.limits.max_running_sessions),
            left_alone,
        }
    }

    /// The sessions of `owner`, or of everyone, that clients never see: each
    /// runs a further chat of another one.
    pub(in crate::host) fn further_chats(&self, owner: Option<&OwnerId>) -> HashSet<String> {
        let theirs = self.sessions.values();
        theirs
            .filter(|entry| entry.parent.is_some())
            .filter(|entry| owner.is_none_or(|owner| *owner == entry.owner))
            .map(|entry| entry.id.as_str().to_owned())
            .collect()
    }
}

impl LiveSession {
    /// Take in what one of its chats does.
    fn see(&mut self, entry: &ChatEntry, first: bool, turn: Option<&OpenTurn>) {
        let chat = &entry.state;
        let time = |ms: i64| Timestamp::from_millisecond(ms).ok();
        if first {
            let is = |status| chat.status & status == status;
            self.failed = is(STATUS_ERROR) && !is(STATUS_INPUT_NEEDED);
        }
        let Some(active) = &chat.active_turn else {
            return;
        };
        if active.id.starts_with(NOTICE_TURN) {
            return;
        }
        self.subagents += u64::from(!first);
        let waits = chat.status & STATUS_INPUT_NEEDED == STATUS_INPUT_NEEDED;
        self.phase = self.phase.min(if waits {
            SessionPhase::Waiting
        } else if self.quiet_ms >= QUIET_MS {
            SessionPhase::Quiet
        } else {
            SessionPhase::Working
        });
        let started = turn.and_then(|turn| time(turn.started_ms));
        let started = started.or_else(|| entry.turn_began());
        self.turn_started = earlier(self.turn_started, started);
        if let Some(turn) = turn {
            let since = turn.waiting_since_ms.and_then(time);
            self.waiting_since = earlier(self.waiting_since, since);
            if let Some(tool) = &turn.tool {
                let since = time(tool.since_ms);
                if self.tool.is_none() || since < self.tool_since {
                    self.tool = Some(tool.name.clone());
                    self.tool_since = since;
                }
            }
        }
    }

    fn join(&mut self, other: Self) {
        let subagents = self.subagents + other.subagents;
        let (turn, waiting) = (
            earlier(self.turn_started, other.turn_started),
            earlier(self.waiting_since, other.waiting_since),
        );
        let failed = self.failed || other.failed;
        if (other.phase, other.quiet_ms) < (self.phase, self.quiet_ms) {
            *self = other;
        }
        self.subagents = subagents;
        self.turn_started = turn;
        self.waiting_since = waiting;
        self.failed = failed;
    }
}

fn earlier(one: Option<Timestamp>, other: Option<Timestamp>) -> Option<Timestamp> {
    match (one, other) {
        (Some(one), Some(other)) => Some(one.min(other)),
        (one, other) => one.or(other),
    }
}

/// What an action other than a turn's start did.
fn step_of(action: &StateAction) -> Option<Step<'_>> {
    Some(match action {
        StateAction::ChatTurnComplete(done) => Step::Ended {
            turn: &done.turn_id,
            how: TurnOutcome::Complete,
            why: None,
        },
        StateAction::ChatTurnCancelled(stop) => Step::Ended {
            turn: &stop.turn_id,
            how: TurnOutcome::Cancelled,
            why: None,
        },
        StateAction::ChatError(failed) => {
            let error = &failed.part.error;
            let why = Reason::of(&error.error_type, &error.message);
            Step::Ended {
                turn: &failed.turn_id,
                how: if why == Reason::LabbyStopped {
                    TurnOutcome::Interrupted
                } else {
                    TurnOutcome::Failed
                },
                why: Some(why),
            }
        }
        StateAction::ChatToolCallStart(call) => {
            let labby = call.meta.as_ref().and_then(|meta| meta.get("labby"));
            let unnamed = labby.is_some_and(|labby| labby["unnamed"] == true);
            if call.tool_name == PLAN {
                return None;
            }
            Step::ToolStarted {
                call: &call.tool_call_id,
                name: (!unnamed).then_some(call.tool_name.as_str()),
            }
        }
        StateAction::ChatToolCallConfirmed(answer) if answer.approved => Step::ToolAllowed {
            call: &answer.tool_call_id,
        },
        StateAction::ChatToolCallConfirmed(answer) => Step::ToolDenied {
            call: &answer.tool_call_id,
        },
        StateAction::ChatToolCallComplete(done) => Step::ToolEnded {
            call: &done.tool_call_id,
            ok: done.result.success,
        },
        _ => return None,
    })
}
