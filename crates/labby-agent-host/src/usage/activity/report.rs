//! What the records of activity add up to.
//!
//! Every type here can also be read, so that the reports of linked Labbys can
//! be put together ([`ActivityReport::merge`]).

use std::collections::{BTreeMap, HashMap, HashSet};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::super::report::{HOURLY_MS, MAX_SPAN_MS, starts};
use super::store::{self, Filter, Turn};
use super::{EventKind, Reason, TurnOutcome};
use crate::{AgentHostError, OwnerId, Result};

/// Most groups, tools or models that a report lists.
const MAX_LISTED: usize = 200;
/// Most problems that a report lists one by one.
const MAX_PROBLEMS: usize = 100;
/// Events read for a report. More than any person's year has.
const MAX_EVENTS: usize = 1_000_000;
/// Turns and events in the report of one session.
const MAX_SESSION_TURNS: usize = 200;
/// How many buckets of the length of a turn a doubling has.
const PARTS: f64 = 8.0;

/// What a report splits turns by, and what it can be narrowed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityDimension {
    /// Whose sessions.
    Person,
    /// The account.
    Account,
    /// Claude, Codex or another agent.
    Agent,
    /// The model in the session's settings when the turn started.
    Model,
    /// The session.
    Session,
    /// How the turn ended.
    Outcome,
    /// Why it failed.
    Reason,
}

impl ActivityDimension {
    /// Every one.
    pub const ALL: [Self; 7] = [
        Self::Person,
        Self::Account,
        Self::Agent,
        Self::Model,
        Self::Session,
        Self::Outcome,
        Self::Reason,
    ];
    /// Those a report can be split by.
    pub const SPLITS: [Self; 4] = [Self::Agent, Self::Account, Self::Model, Self::Person];

    /// Its name in the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Account => "account",
            Self::Agent => "agent",
            Self::Model => "model",
            Self::Session => "session",
            Self::Outcome => "outcome",
            Self::Reason => "reason",
        }
    }

    /// The one that `name` names.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|one| one.as_str() == name)
    }

    const fn column(self) -> &'static str {
        match self {
            Self::Person => "owner",
            Self::Account => "account",
            Self::Agent => "provider",
            Self::Model => "model",
            Self::Session => "session",
            Self::Outcome => "state",
            Self::Reason => "reason",
        }
    }

    fn of(self, turn: &Turn) -> Option<&str> {
        match self {
            Self::Person => Some(&turn.owner),
            Self::Account => turn.account.as_deref(),
            Self::Agent => Some(&turn.provider),
            Self::Model => turn.model.as_deref(),
            Self::Session => Some(&turn.session),
            Self::Outcome => Some(turn.state.as_str()),
            Self::Reason => turn.reason.map(Reason::as_str),
        }
    }
}

/// What to report.
#[derive(Debug, Clone)]
pub struct ActivityQuery {
    /// Whose sessions. `None` is everyone's, which the caller has to be
    /// allowed.
    pub owner: Option<OwnerId>,
    /// Turns that started at or after this time,
    pub since: Timestamp,
    /// and before this one.
    pub until: Timestamp,
    /// What to split them by.
    pub by: ActivityDimension,
    /// Only those with these values. `None` is a turn without one.
    pub only: Vec<(ActivityDimension, Option<String>)>,
    /// Only turns that called this tool.
    pub tool: Option<String>,
    /// Where days begin.
    pub time_zone: TimeZone,
}

impl ActivityQuery {
    pub(in crate::usage) fn check(&self) -> Result<()> {
        let span = self.until.as_millisecond() - self.since.as_millisecond();
        let refuse = |why: &str| Err(AgentHostError::InvalidRequest(why.to_owned()));
        if span <= 0 {
            return refuse("`since` must be before `until`");
        }
        if span > MAX_SPAN_MS {
            return refuse("an activity report covers at most 400 days; ask for a shorter time");
        }
        Ok(())
    }

    fn filter(&self) -> Filter {
        let owner = self.owner.as_ref();
        let owner = owner.map(|owner| ("owner", Some(owner.as_str().to_owned())));
        let only = self.only.iter();
        Filter {
            since_ms: self.since.as_millisecond(),
            until_ms: self.until.as_millisecond(),
            only: owner
                .into_iter()
                .chain(only.map(|(by, value)| (by.column(), value.clone())))
                .collect(),
            tool: self.tool.clone(),
        }
    }
}

/// How long turns took, in buckets that grow with the length, so that reports
/// can be put together. A length read from it is right to about 5%.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lengths {
    /// Half of the turns took at most this long.
    pub median_ms: Option<u64>,
    /// 19 of 20 did.
    pub p95_ms: Option<u64>,
    /// How many are in each bucket.
    pub buckets: BTreeMap<u32, u64>,
}

impl Lengths {
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub(super) fn add(&mut self, ms: u64) {
        let bucket = ((ms as f64 + 1.0).log2() * PARTS).round() as u32;
        *self.buckets.entry(bucket).or_default() += 1;
    }

    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    fn at(&self, part: f64) -> Option<u64> {
        // The counts can be another Labby's.
        let all = (self.buckets.values()).fold(0_u64, |all, count| all.saturating_add(*count));
        let wanted = (all as f64 * part).ceil() as u64;
        let mut seen = 0_u64;
        for (bucket, count) in &self.buckets {
            seen = seen.saturating_add(*count);
            if seen >= wanted.max(1) {
                let ms = (f64::from((*bucket).min(500)) / PARTS).exp2() - 1.0;
                return Some(ms.round() as u64);
            }
        }
        None
    }

    pub(super) fn finish(&mut self) {
        self.median_ms = self.at(0.5);
        self.p95_ms = self.at(0.95);
    }
}

/// Turns added up.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Activity {
    /// Turns of people's chats. The counts up to `recovered` are of these.
    pub turns: u64,
    /// Those that run or wait now.
    pub running: u64,
    /// Those the agent finished.
    pub complete: u64,
    /// Those a person stopped.
    pub cancelled: u64,
    /// Those that ended in an error.
    pub failed: u64,
    /// Those that Labby's own stop cut short.
    pub interrupted: u64,
    /// Those that went on after an error.
    pub retried: u64,
    /// Those that finished then.
    pub recovered: u64,
    /// Turns of subagents, which work for one of the turns above.
    pub subagent_turns: u64,
    /// Those that ended in an error.
    pub subagent_failed: u64,
    /// How long the turns ran, waiting included, all added up. This and the
    /// other times are `None` when there is none to add up.
    pub ran_ms: Option<u64>,
    /// Turns that `ran_ms` lacks at least the end of: they still run, or
    /// Labby's own stop cut them short.
    pub ran_unknown: u64,
    /// How long they waited for a person.
    pub waited_ms: Option<u64>,
    /// Such turns that waited.
    pub waited_unknown: u64,
    /// How often they did.
    pub questions: u64,
    /// Tool calls, those of subagents included, as are the next three.
    pub tools: u64,
    /// Those that failed.
    pub tools_failed: u64,
    /// Those a person did not allow.
    pub tools_denied: u64,
    /// How long they took, all added up. Tools can run side by side.
    pub tool_ms: Option<u64>,
    /// Such turns that called tools.
    pub tool_unknown: u64,
}

/// Add `ms` to a time of which some may not be known.
fn add_time(sum: &mut Option<u64>, ms: Option<u64>) {
    if let Some(ms) = ms {
        *sum = Some(sum.unwrap_or(0).saturating_add(ms));
    }
}

impl Activity {
    fn add(&mut self, turn: &Turn) {
        self.questions += turn.questions;
        self.tools += turn.tools;
        self.tools_failed += turn.tools_failed;
        self.tools_denied += turn.tools_denied;
        // What was saved of a turn whose end is not known is only a part.
        let known = |ms: u64| (turn.ended || ms > 0).then_some(ms);
        if turn.tools > 0 {
            add_time(&mut self.tool_ms, known(turn.tool_ms));
            self.tool_unknown += u64::from(!turn.ended);
        }
        // Also of a subagent: its own chat is what then waits.
        if turn.questions > 0 {
            add_time(&mut self.waited_ms, known(turn.waited_ms));
            self.waited_unknown += u64::from(!turn.ended);
        }
        if turn.subagent {
            self.subagent_turns += 1;
            self.subagent_failed += u64::from(turn.state == TurnOutcome::Failed);
            return;
        }
        self.turns += 1;
        *match turn.state {
            TurnOutcome::Running => &mut self.running,
            TurnOutcome::Complete => &mut self.complete,
            TurnOutcome::Cancelled => &mut self.cancelled,
            TurnOutcome::Failed => &mut self.failed,
            TurnOutcome::Interrupted => &mut self.interrupted,
        } += 1;
        if turn.resumed > 0 {
            self.retried += 1;
            self.recovered += u64::from(turn.state == TurnOutcome::Complete);
        }
        add_time(&mut self.ran_ms, known(turn.ran_ms));
        self.ran_unknown += u64::from(!turn.ended);
    }

    fn merge(&mut self, other: &Self) {
        for (mine, theirs) in [
            (&mut self.turns, other.turns),
            (&mut self.running, other.running),
            (&mut self.complete, other.complete),
            (&mut self.cancelled, other.cancelled),
            (&mut self.failed, other.failed),
            (&mut self.interrupted, other.interrupted),
            (&mut self.retried, other.retried),
            (&mut self.recovered, other.recovered),
            (&mut self.subagent_turns, other.subagent_turns),
            (&mut self.subagent_failed, other.subagent_failed),
            (&mut self.ran_unknown, other.ran_unknown),
            (&mut self.waited_unknown, other.waited_unknown),
            (&mut self.questions, other.questions),
            (&mut self.tools, other.tools),
            (&mut self.tools_failed, other.tools_failed),
            (&mut self.tools_denied, other.tools_denied),
            (&mut self.tool_unknown, other.tool_unknown),
        ] {
            *mine = mine.saturating_add(theirs);
        }
        add_time(&mut self.ran_ms, other.ran_ms);
        add_time(&mut self.waited_ms, other.waited_ms);
        add_time(&mut self.tool_ms, other.tool_ms);
    }
}

/// What happened to agents.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentEvents {
    /// Agents that started for a new chat.
    pub started: u64,
    /// Agents that started again for an earlier one.
    pub started_again: u64,
    /// Agents that did not start.
    pub start_failed: u64,
    /// How often an agent was left alone for a while because it kept failing
    /// to start.
    pub set_aside: u64,
    /// Agents whose process ended by itself.
    pub exited: u64,
    /// How often an account was at a limit.
    pub at_limit: u64,
    /// Chats that moved to another account.
    pub account_moved: u64,
    /// Chats that could not.
    pub account_move_failed: u64,
}

impl AgentEvents {
    fn of(&mut self, kind: EventKind) -> Option<&mut u64> {
        Some(match kind {
            EventKind::Started => &mut self.started,
            EventKind::StartedAgain => &mut self.started_again,
            EventKind::StartFailed => &mut self.start_failed,
            EventKind::SetAside => &mut self.set_aside,
            EventKind::Exited => &mut self.exited,
            EventKind::AtLimit => &mut self.at_limit,
            EventKind::AccountMoved => &mut self.account_moved,
            EventKind::AccountMoveFailed => &mut self.account_move_failed,
            EventKind::Lost => return None,
        })
    }

    fn merge(&mut self, other: &Self) {
        let mut other = other.clone();
        for kind in EventKind::ALL {
            let theirs = other.of(*kind).map_or(0, |count| *count);
            if let Some(mine) = self.of(*kind) {
                *mine = mine.saturating_add(theirs);
            }
        }
    }
}

/// One value of [`ActivityQuery::by`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityGroup {
    /// Its id. `None` for turns without one.
    pub key: Option<String>,
    /// What it is called, once somebody looked that up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The agent of its turns, when it is one.
    pub provider: Option<String>,
    /// Its turns.
    #[serde(flatten)]
    pub activity: Activity,
}

/// One hour or day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityBucket {
    /// When it begins.
    pub start: Timestamp,
    /// The turns that started in it.
    #[serde(flatten)]
    pub activity: Activity,
}

/// Why turns failed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReasonCount {
    /// The reason.
    pub reason: String,
    /// The turns that failed for it, those that went on and finished included.
    pub turns: u64,
}

/// What one tool did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCount {
    /// Its name, as its agent gives it.
    pub tool: String,
    /// Its calls.
    pub calls: u64,
    /// Those that failed.
    pub failed: u64,
    /// Those a person did not allow.
    pub denied: u64,
    /// How long they took, all added up, as far as that is known.
    pub ms: u64,
    /// The calls that `ms` is of: not those a person did not allow, nor those
    /// of a turn whose end is not known.
    pub timed: u64,
}

impl ToolCount {
    fn new((tool, [calls, failed, denied, ms, timed]): (String, [u64; 5])) -> Self {
        Self {
            tool,
            calls,
            failed,
            denied,
            ms,
            timed,
        }
    }
}

/// Something that happened to a session's agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentEvent {
    /// When.
    pub at: Timestamp,
    /// What, one of [`EventKind`].
    pub kind: String,
    /// Why, one of [`Reason`].
    pub reason: Option<String>,
    /// The session.
    pub session: Option<String>,
    /// Its title, once somebody looked that up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The agent.
    pub provider: Option<String>,
    /// Its account.
    pub account: Option<String>,
    /// What the account is called.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    /// The account a chat moved to.
    pub to_account: Option<String>,
    /// What that one is called.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_account_label: Option<String>,
    /// How long a start took, or how long an agent is left alone.
    pub ms: Option<u64>,
    /// The Labby it is from, when several are put together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labby: Option<String>,
}

impl AgentEvent {
    fn new(event: store::Event) -> Self {
        Self {
            at: time(event.at_ms),
            kind: event.kind.as_str().to_owned(),
            reason: event.reason.map(|reason| reason.as_str().to_owned()),
            session: event.session,
            title: None,
            provider: event.provider,
            account: event.account,
            account_label: None,
            to_account: event.to_account,
            to_account_label: None,
            ms: event.amount.and_then(|ms| u64::try_from(ms).ok()),
            labby: None,
        }
    }
}

/// How turns went over a time span.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityReport {
    /// Its start.
    pub since: Timestamp,
    /// Its end.
    pub until: Timestamp,
    /// What `groups` splits it by.
    pub by: String,
    /// `hour` or `day`.
    pub bucket: String,
    /// All of it.
    pub totals: Activity,
    /// Sessions with a turn in it.
    pub sessions: u64,
    /// How long the turns took that the agent finished.
    pub lengths: Lengths,
    /// It split by `by`, the most turns first.
    pub groups: Vec<ActivityGroup>,
    /// Groups there was no room for.
    pub more_groups: u64,
    /// It over time, empty hours and days included.
    pub series: Vec<ActivityBucket>,
    /// Why turns failed, the most frequent first.
    pub reasons: Vec<ReasonCount>,
    /// The tools, the most called first.
    pub tools: Vec<ToolCount>,
    /// Tools there was no room for.
    pub more_tools: u64,
    /// What happened to agents. When only some turns are asked for, those of
    /// the sessions that these turns are in.
    pub agents: AgentEvents,
    /// The newest things that went wrong with agents, newest first.
    pub problems: Vec<AgentEvent>,
    /// When the first turn on record started. What ran before is not known.
    pub recorded_from: Option<Timestamp>,
    /// Records that were lost because saving failed for too long.
    pub lost: u64,
}

fn time(ms: i64) -> Timestamp {
    Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH)
}

/// Cut `all` to `most`, and say how many went.
fn cut<T>(all: &mut Vec<T>, most: usize) -> u64 {
    let more = all.len().saturating_sub(most);
    all.truncate(most);
    u64::try_from(more).unwrap_or(u64::MAX)
}

fn sort_groups(groups: &mut [ActivityGroup]) {
    let size = |group: &ActivityGroup| {
        let activity = &group.activity;
        (activity.turns, activity.subagent_turns, activity.tools)
    };
    groups.sort_by(|a, b| size(b).cmp(&size(a)).then_with(|| a.key.cmp(&b.key)));
}

fn sort_tools(tools: &mut [ToolCount]) {
    tools.sort_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.tool.cmp(&b.tool)));
}

fn sort_reasons(reasons: &mut [ReasonCount]) {
    reasons.sort_by(|a, b| {
        let order = b.turns.cmp(&a.turns);
        order.then_with(|| a.reason.cmp(&b.reason))
    });
}

pub(in crate::usage) fn build(
    connection: &Connection,
    query: &ActivityQuery,
) -> Result<ActivityReport> {
    query.check()?;
    let filter = query.filter();
    let hourly = filter.until_ms - filter.since_ms <= HOURLY_MS;
    let starts = starts(query.since, query.until, &query.time_zone, hourly)?;
    let mut series = vec![Activity::default(); starts.len()];
    let mut totals = Activity::default();
    let mut lengths = Lengths::default();
    let mut sessions = HashSet::new();
    let mut reasons: HashMap<Reason, u64> = HashMap::new();
    // The provider is dropped once two turns of a group differ in it.
    let mut groups: HashMap<Option<String>, (Option<String>, Activity)> = HashMap::new();
    store::turns(connection, &filter, |turn| {
        totals.add(&turn);
        let at = starts.partition_point(|start| *start <= turn.started_ms);
        if let Some(bucket) = at.checked_sub(1).and_then(|at| series.get_mut(at)) {
            bucket.add(&turn);
        }
        if !turn.subagent {
            if turn.state == TurnOutcome::Complete {
                lengths.add(turn.ran_ms);
            }
            if let Some(reason) = turn.reason {
                *reasons.entry(reason).or_default() += 1;
            }
        }
        let key = query.by.of(&turn).map(str::to_owned);
        let group = groups
            .entry(key)
            .or_insert_with(|| (Some(turn.provider.clone()), Activity::default()));
        if group.0.as_ref() != Some(&turn.provider) {
            group.0 = None;
        }
        group.1.add(&turn);
        if !sessions.contains(&turn.session) {
            sessions.insert(turn.session);
        }
    })?;
    lengths.finish();
    let mut groups: Vec<_> = groups
        .into_iter()
        .map(|(key, (provider, activity))| ActivityGroup {
            key,
            label: None,
            provider,
            activity,
        })
        .collect();
    sort_groups(&mut groups);
    let more_groups = cut(&mut groups, MAX_LISTED);
    let mut reasons: Vec<_> = reasons
        .into_iter()
        .map(|(reason, turns)| ReasonCount {
            reason: reason.as_str().to_owned(),
            turns,
        })
        .collect();
    sort_reasons(&mut reasons);
    let mut tools: Vec<_> = store::tools(connection, &filter)?
        .into_iter()
        .map(ToolCount::new)
        .collect();
    sort_tools(&mut tools);
    let more_tools = cut(&mut tools, MAX_LISTED);
    let mut agents = AgentEvents::default();
    let mut problems = Vec::new();
    store::events(connection, &filter, MAX_EVENTS, |event| {
        if let Some(count) = agents.of(event.kind) {
            *count += 1;
        }
        if event.kind.is_problem() && problems.len() < MAX_PROBLEMS {
            problems.push(AgentEvent::new(event));
        }
    })?;
    Ok(ActivityReport {
        since: query.since,
        until: query.until,
        by: query.by.as_str().to_owned(),
        bucket: if hourly { "hour" } else { "day" }.to_owned(),
        totals,
        sessions: u64::try_from(sessions.len()).unwrap_or(u64::MAX),
        lengths,
        groups,
        more_groups,
        series: (starts.iter().zip(series))
            .map(|(start, activity)| ActivityBucket {
                start: time(*start),
                activity,
            })
            .collect(),
        reasons,
        tools,
        more_tools,
        agents,
        problems,
        recorded_from: store::first(connection, query.owner.as_ref())?.map(time),
        lost: store::lost(connection, &filter)?,
    })
}

impl ActivityReport {
    /// Add another Labby's report over the same time, split the same way.
    pub fn merge(&mut self, other: Self) {
        self.totals.merge(&other.totals);
        self.sessions = self.sessions.saturating_add(other.sessions);
        for (bucket, count) in other.lengths.buckets {
            let mine = self.lengths.buckets.entry(bucket).or_default();
            *mine = mine.saturating_add(count);
        }
        self.lengths.finish();
        for theirs in other.groups {
            // Accounts and people have ids of their own on each Labby.
            let same = |mine: &&mut ActivityGroup| match self.by.as_str() {
                "agent" | "model" => mine.key == theirs.key,
                _ => mine.key == theirs.key && mine.label == theirs.label,
            };
            match self.groups.iter_mut().find(same) {
                Some(mine) => {
                    if mine.provider != theirs.provider {
                        mine.provider = None;
                    }
                    mine.activity.merge(&theirs.activity);
                }
                None => self.groups.push(theirs),
            }
        }
        sort_groups(&mut self.groups);
        let more = cut(&mut self.groups, MAX_LISTED).saturating_add(other.more_groups);
        self.more_groups = self.more_groups.saturating_add(more);
        for theirs in other.series {
            if let Some(mine) = (self.series.iter_mut()).find(|mine| mine.start == theirs.start) {
                mine.activity.merge(&theirs.activity);
            }
        }
        for theirs in other.reasons {
            match (self.reasons.iter_mut()).find(|mine| mine.reason == theirs.reason) {
                Some(mine) => mine.turns = mine.turns.saturating_add(theirs.turns),
                None => self.reasons.push(theirs),
            }
        }
        sort_reasons(&mut self.reasons);
        for theirs in other.tools {
            match (self.tools.iter_mut()).find(|mine| mine.tool == theirs.tool) {
                Some(mine) => {
                    mine.calls = mine.calls.saturating_add(theirs.calls);
                    mine.failed = mine.failed.saturating_add(theirs.failed);
                    mine.denied = mine.denied.saturating_add(theirs.denied);
                    mine.ms = mine.ms.saturating_add(theirs.ms);
                    mine.timed = mine.timed.saturating_add(theirs.timed);
                }
                None => self.tools.push(theirs),
            }
        }
        sort_tools(&mut self.tools);
        let more = cut(&mut self.tools, MAX_LISTED).saturating_add(other.more_tools);
        self.more_tools = self.more_tools.saturating_add(more);
        self.agents.merge(&other.agents);
        self.problems.extend(other.problems);
        self.problems
            .sort_by_key(|problem| std::cmp::Reverse(problem.at));
        self.problems.truncate(MAX_PROBLEMS);
        self.recorded_from = match (self.recorded_from, other.recorded_from) {
            (Some(mine), Some(theirs)) => Some(mine.min(theirs)),
            (mine, theirs) => mine.or(theirs),
        };
        self.lost = self.lost.saturating_add(other.lost);
    }
}

// ── Sessions ───────────────────────────────────────────────────────────

/// The turns of one session in a time span.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionActivity {
    /// Whose it is.
    pub owner: String,
    /// The agent of its newest turn.
    pub provider: String,
    /// The account of its newest turn.
    pub account: Option<String>,
    /// The model of its newest turn.
    pub model: Option<String>,
    /// When its newest turn started.
    pub last_turn: Timestamp,
    /// How that turn stands.
    pub outcome: TurnOutcome,
    /// Why its newest failed turn failed.
    pub reason: Option<Reason>,
    /// All its turns.
    pub activity: Activity,
}

/// What each session did, by its id.
pub(in crate::usage) fn sessions(
    connection: &Connection,
    query: &ActivityQuery,
) -> Result<HashMap<String, SessionActivity>> {
    query.check()?;
    let mut sessions: HashMap<String, (SessionActivity, i64)> = HashMap::new();
    store::turns(connection, &query.filter(), |turn| {
        let (session, failed) = sessions.entry(turn.session.clone()).or_insert_with(|| {
            let session = SessionActivity {
                owner: turn.owner.clone(),
                provider: String::new(),
                account: None,
                model: None,
                last_turn: Timestamp::UNIX_EPOCH,
                outcome: turn.state,
                reason: None,
                activity: Activity::default(),
            };
            (session, i64::MIN)
        });
        session.activity.add(&turn);
        if turn.reason.is_some() && turn.started_ms >= *failed {
            *failed = turn.started_ms;
            session.reason = turn.reason;
        }
        let started = time(turn.started_ms);
        // A subagent's turn is newer than the one it works for.
        let first = session.provider.is_empty();
        if first || (!turn.subagent && started >= session.last_turn) {
            session.last_turn = started;
            session.outcome = turn.state;
            session.provider = turn.provider;
            session.account = turn.account;
            session.model = turn.model;
        }
    })?;
    let sessions = sessions.into_iter();
    Ok(sessions.map(|(id, (session, _))| (id, session)).collect())
}

/// One turn of a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnActivity {
    /// When it started.
    pub started: Timestamp,
    /// When it ended, when that is known.
    pub ended: Option<Timestamp>,
    /// How it stands, one of [`TurnOutcome`].
    pub outcome: String,
    /// Why it failed last, one of [`Reason`].
    pub reason: Option<String>,
    /// How often it went on after an error.
    pub retries: u64,
    /// It worked for another turn.
    pub subagent: bool,
    /// The agent.
    pub provider: String,
    /// Its account.
    pub account: Option<String>,
    /// What the account is called.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    /// The model in the session's settings when it started.
    pub model: Option<String>,
    /// How long it ran, waiting included. `None` when that is not known.
    pub ran_ms: Option<u64>,
    /// How long it waited for a person. `None` when that is not known.
    pub waited_ms: Option<u64>,
    /// How often it did.
    pub questions: u64,
    /// The tools it called, the most called first.
    pub tools: Vec<ToolCount>,
    /// It went on after Labby stopped, as a newer one of these turns. That one
    /// has the tokens and the cost of both, which cannot be told apart.
    pub went_on: bool,
    /// All its tokens. `None` when they are not known.
    pub tokens: Option<u64>,
    /// Its cost at the provider's API prices, when the agent gives one.
    pub cost_usd: Option<f64>,
}

/// The newest turns of one session, and what happened to its agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionReport {
    /// Whose it is, by its records. `None` when there is none.
    #[serde(skip)]
    pub owner: Option<String>,
    /// Newest first.
    pub turns: Vec<TurnActivity>,
    /// There are older ones.
    pub more_turns: bool,
    /// Newest first.
    pub events: Vec<AgentEvent>,
    /// The tokens of all its turns that told them. `None` when none did.
    pub tokens: Option<u64>,
    /// Their cost at the provider's API prices, as far as agents give it.
    pub cost_usd: Option<f64>,
}

pub(in crate::usage) fn session(
    connection: &Connection,
    machine: &str,
    owner: Option<&OwnerId>,
    session: &str,
) -> Result<SessionReport> {
    let whose = owner.map(|owner| ("owner", Some(owner.as_str().to_owned())));
    let filter = Filter {
        since_ms: i64::MIN,
        until_ms: i64::MAX,
        only: std::iter::once(("session", Some(session.to_owned())))
            .chain(whose)
            .collect(),
        tool: None,
    };
    let mut found = store::of_session(connection, machine, &filter, MAX_SESSION_TURNS + 1)?;
    let more_turns = cut(&mut found, MAX_SESSION_TURNS) > 0;
    let mut whose = found.first().map(|one| one.turn.owner.clone());
    let mut turns = Vec::with_capacity(found.len());
    for one in found {
        let tools = store::tools_of(connection, one.id)?.into_iter();
        let mut tools: Vec<_> = tools.map(ToolCount::new).collect();
        sort_tools(&mut tools);
        let turn = one.turn;
        #[allow(clippy::cast_precision_loss)]
        turns.push(TurnActivity {
            started: time(turn.started_ms),
            ended: one.ended_ms.map(time),
            outcome: turn.state.as_str().to_owned(),
            reason: turn.reason.map(|reason| reason.as_str().to_owned()),
            retries: turn.resumed,
            subagent: turn.subagent,
            provider: turn.provider,
            account: turn.account,
            account_label: None,
            model: turn.model,
            // It ran on after what was saved last.
            ran_ms: turn.ended.then_some(turn.ran_ms),
            waited_ms: (turn.ended || turn.questions == 0).then_some(turn.waited_ms),
            questions: turn.questions,
            tools,
            went_on: one.went_on,
            tokens: one.tokens,
            cost_usd: one.cost_micros.map(|micros| micros as f64 / 1e6),
        });
    }
    let mut events = Vec::new();
    store::events(connection, &filter, MAX_SESSION_TURNS, |event| {
        whose.get_or_insert_with(|| event.owner.clone());
        events.push(AgentEvent::new(event));
    })?;
    let (tokens, cost_micros) = store::used_by(connection, machine, owner, session)?;
    #[allow(clippy::cast_precision_loss)]
    Ok(SessionReport {
        owner: whose,
        turns,
        more_turns,
        events,
        tokens,
        cost_usd: cost_micros.map(|micros| micros as f64 / 1e6),
    })
}
