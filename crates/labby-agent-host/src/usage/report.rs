//! Totals over a time span: of everything, of each person, account or model,
//! and of each hour or day.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher as _, RandomState};

use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan as _, Unit};
use serde::{Deserialize, Serialize};

use super::counts::{Counts, sum};
use super::row::{TurnState, UsageRow};
use crate::{AgentHostError, OwnerId, Result};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Longest span of a report.
pub(super) const MAX_SPAN_MS: i64 = 400 * DAY_MS;
/// Spans up to this long are drawn by the hour.
pub(super) const HOURLY_MS: i64 = 2 * DAY_MS + 1;
/// Most groups a report lists.
pub const MAX_GROUPS: usize = 500;

/// What a report splits use by, and what it can be narrowed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dimension {
    /// Whose chats.
    Person,
    /// The Labby that ran the turn.
    Machine,
    /// The Claude or Codex account.
    Account,
    /// The pool the account was in.
    Pool,
    /// Claude, Codex or another agent.
    Agent,
    /// The model.
    Model,
    /// The chat, with the subagents that worked for it.
    Chat,
}

impl Dimension {
    /// Every one, in the order they are offered.
    pub const ALL: [Self; 7] = [
        Self::Person,
        Self::Machine,
        Self::Account,
        Self::Pool,
        Self::Agent,
        Self::Model,
        Self::Chat,
    ];

    /// Its name in the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Machine => "machine",
            Self::Account => "account",
            Self::Pool => "pool",
            Self::Agent => "agent",
            Self::Model => "model",
            Self::Chat => "chat",
        }
    }

    /// The one that `name` names.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|one| one.as_str() == name)
    }

    /// `row`'s value. The model is in the row's parts, not here.
    fn of(self, row: &UsageRow) -> Option<&str> {
        match self {
            Self::Person => Some(&row.owner),
            Self::Machine => Some(&row.machine),
            Self::Account => row.account.as_deref(),
            Self::Pool => row.pool.as_deref(),
            Self::Agent => Some(&row.provider),
            Self::Chat => Some(&row.session),
            Self::Model => None,
        }
    }
}

/// What to report.
#[derive(Debug, Clone)]
pub struct Query {
    /// Whose use. `None` is everyone's, which the caller has to be allowed.
    pub owner: Option<OwnerId>,
    /// Turns that started at or after this time,
    pub since: Timestamp,
    /// and before this one.
    pub until: Timestamp,
    /// What to split it by.
    pub by: Dimension,
    /// Only turns with these values. `None` is a turn without one, such as an
    /// account in no pool.
    pub only: Vec<(Dimension, Option<String>)>,
    /// Where days begin.
    pub time_zone: TimeZone,
    /// How many groups to list, the largest first.
    pub limit: usize,
}

impl Query {
    pub(super) fn check(&self) -> Result<()> {
        let span = self.until.as_millisecond() - self.since.as_millisecond();
        let refuse = |why: &str| Err(AgentHostError::InvalidRequest(why.to_owned()));
        if span <= 0 {
            return refuse("`since` must be before `until`");
        }
        if span > MAX_SPAN_MS {
            return refuse("a usage report covers at most 400 days; ask for a shorter time");
        }
        Ok(())
    }
}

/// Use added up. A sum holds what is known; the counts of turns beside it say
/// how much is not.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Use {
    /// Input that came from no cache. `None` when no turn told it.
    pub input_tokens: Option<u64>,
    /// Input read from the provider's cache.
    pub cache_read_tokens: Option<u64>,
    /// Input written to the provider's cache.
    pub cache_write_tokens: Option<u64>,
    /// Output, reasoning included.
    pub output_tokens: Option<u64>,
    /// All four together.
    pub total_tokens: Option<u64>,
    /// Turns, those of subagents included.
    pub turns: u64,
    /// Turns that run now and have not told their use yet.
    pub turns_running: u64,
    /// Turns that ended and whose use is not known.
    pub turns_unknown: u64,
    /// Turns whose use is known only in part.
    pub turns_partial: u64,
    /// Their cost at the provider's API prices, as the agent estimates it. An
    /// account with a plan does not pay this.
    pub cost_usd: Option<f64>,
    /// Turns with no known cost.
    pub turns_without_cost: u64,
}

/// One person, account or other value of [`Query::by`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Group {
    /// Its id. `None` for turns without one.
    pub key: Option<String>,
    /// The agent of its turns, when it is one.
    pub provider: Option<String>,
    /// Whose it is, when it is one person's.
    pub owner: Option<String>,
    /// The Labby that lent the account, when another one did.
    pub account_home: Option<String>,
    /// What it used.
    #[serde(flatten)]
    pub used: Use,
}

/// One hour or day.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bucket {
    /// When it begins.
    pub start: Timestamp,
    /// What was used in turns that started in it.
    #[serde(flatten)]
    pub used: Use,
}

/// How recording goes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recording {
    /// Whether use is saved as it comes in.
    pub ok: bool,
    /// Turns that wait to be saved. They are counted in the report.
    pub waiting: u64,
    /// Since when saving fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failing_since: Option<Timestamp>,
    /// Why, and what to do about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Use over a time span.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    /// Its start.
    pub since: Timestamp,
    /// Its end.
    pub until: Timestamp,
    /// What `groups` splits it by.
    pub by: &'static str,
    /// `hour` or `day`.
    pub bucket: &'static str,
    /// All of it.
    pub totals: Use,
    /// It split by `by`, the largest first.
    pub groups: Vec<Group>,
    /// Groups there was no room for.
    pub more_groups: usize,
    /// It over time, empty hours and days included.
    pub series: Vec<Bucket>,
    /// When the first turn on record started. What ran before is not known.
    pub recorded_from: Option<Timestamp>,
    /// Turns whose use was lost because saving failed for too long.
    pub turns_lost: u64,
    /// How recording goes now.
    pub recording: Recording,
}

#[derive(Default)]
struct Sum {
    counts: Counts,
    turns: HashSet<u64>,
    running: HashSet<u64>,
    unknown: HashSet<u64>,
    partial: HashSet<u64>,
    cost_micros: Option<i64>,
    no_cost: HashSet<u64>,
}

/// One row, or one model's part of it.
struct Part<'a> {
    row: &'a UsageRow,
    turn: Option<u64>,
    counts: Counts,
    /// The cost is the whole row's, so a part of it has none.
    cost: Option<i64>,
}

impl Sum {
    fn add(&mut self, part: &Part<'_>) {
        self.counts.add(part.counts);
        if let Some(cost) = part.cost {
            self.cost_micros = Some(self.cost_micros.unwrap_or(0).saturating_add(cost));
        }
        let Some(turn) = part.turn else {
            return;
        };
        self.turns.insert(turn);
        let known = part.counts.is_known();
        if !known && part.row.state == TurnState::Open {
            self.running.insert(turn);
            return;
        }
        if !known {
            self.unknown.insert(turn);
        } else if part.row.state == TurnState::Interrupted || part.row.problem.is_some() {
            self.partial.insert(turn);
        }
        // A turn that called no model cost nothing.
        if part.cost.is_none() && part.counts.total() != Some(0) {
            self.no_cost.insert(turn);
        }
    }

    fn finish(self) -> Use {
        let count = |turns: &HashSet<u64>| u64::try_from(turns.len()).unwrap_or(u64::MAX);
        #[allow(clippy::cast_precision_loss)]
        Use {
            input_tokens: self.counts.input,
            cache_read_tokens: self.counts.cache_read,
            cache_write_tokens: self.counts.cache_write,
            output_tokens: self.counts.output,
            total_tokens: self.counts.total(),
            turns: count(&self.turns),
            turns_running: count(&self.running),
            turns_unknown: count(&self.unknown),
            turns_partial: count(&self.partial),
            cost_usd: self.cost_micros.map(|micros| micros as f64 / 1e6),
            turns_without_cost: count(&self.no_cost),
        }
    }
}

/// A value all of a group's rows share, or none.
#[derive(Default)]
enum Shared {
    #[default]
    Unset,
    One(Option<String>),
    Many,
}

impl Shared {
    fn see(&mut self, value: Option<&str>) {
        *self = match std::mem::take(self) {
            Self::Unset => Self::One(value.map(str::to_owned)),
            Self::One(one) if one.as_deref() == value => Self::One(one),
            Self::One(_) | Self::Many => Self::Many,
        };
    }

    fn get(self) -> Option<String> {
        match self {
            Self::One(one) => one,
            Self::Unset | Self::Many => None,
        }
    }
}

#[derive(Default)]
struct GroupSum {
    sum: Sum,
    provider: Shared,
    owner: Shared,
    account_home: Shared,
}

/// Adds rows up as they are read.
pub(super) struct Builder<'a> {
    query: &'a Query,
    hourly: bool,
    starts: Vec<i64>,
    hasher: RandomState,
    totals: Sum,
    groups: HashMap<Option<String>, GroupSum>,
    series: Vec<Sum>,
}

impl<'a> Builder<'a> {
    pub(super) fn new(query: &'a Query) -> Result<Self> {
        query.check()?;
        let span = query.until.as_millisecond() - query.since.as_millisecond();
        let hourly = span <= HOURLY_MS;
        let starts = starts(query.since, query.until, &query.time_zone, hourly)?;
        Ok(Self {
            query,
            hourly,
            series: starts.iter().map(|_| Sum::default()).collect(),
            starts,
            hasher: RandomState::new(),
            totals: Sum::default(),
            groups: HashMap::new(),
        })
    }

    /// Whether the report covers `row`, but for its model.
    pub(super) fn covers(&self, row: &UsageRow) -> bool {
        row.state != TurnState::Void
            && row.started_ms >= self.query.since.as_millisecond()
            && row.started_ms < self.query.until.as_millisecond()
            && (self.query.owner.as_ref()).is_none_or(|owner| owner.as_str() == row.owner)
    }

    pub(super) fn add(&mut self, row: &UsageRow) {
        let matches = |(by, value): &(Dimension, Option<String>)| {
            *by == Dimension::Model || by.of(row) == value.as_deref()
        };
        if !self.covers(row) || !self.query.only.iter().all(matches) {
            return;
        }
        let turn =
            (row.turn.as_ref()).map(|turn| self.hasher.hash_one((&row.machine, &row.chat, turn)));
        let is_whole = row.models.len() <= 1;
        let parts: Vec<_> = if row.models.is_empty() {
            vec![(None, Counts::default())]
        } else {
            let of = |entry: &'_ super::ModelUse| (entry.model.clone(), entry.counts);
            row.models.iter().map(of).collect()
        };
        let wanted = |model: &Option<String>| {
            (self.query.only.iter()).all(|(by, value)| *by != Dimension::Model || value == model)
        };
        let all = parts.len();
        let parts: Vec<_> = parts
            .into_iter()
            .filter(|(model, _)| wanted(model))
            .collect();
        if parts.is_empty() {
            return;
        }
        let mut whole = Part {
            row,
            turn,
            counts: Counts::default(),
            cost: row.cost_micros.filter(|_| parts.len() == all),
        };
        for (_, counts) in &parts {
            whole.counts.add(*counts);
        }
        self.totals.add(&whole);
        let at = self
            .starts
            .partition_point(|start| *start <= row.started_ms);
        if let Some(bucket) = at.checked_sub(1).and_then(|at| self.series.get_mut(at)) {
            bucket.add(&whole);
        }
        if self.query.by == Dimension::Model {
            for (model, counts) in parts {
                let part = Part {
                    counts,
                    cost: row.cost_micros.filter(|_| is_whole),
                    ..whole
                };
                self.group(model, &part);
            }
        } else {
            let key = self.query.by.of(row).map(str::to_owned);
            self.group(key, &whole);
        }
    }

    fn group(&mut self, key: Option<String>, part: &Part<'_>) {
        let group = self.groups.entry(key).or_default();
        group.sum.add(part);
        group.provider.see(Some(&part.row.provider));
        group.owner.see(Some(&part.row.owner));
        group.account_home.see(part.row.account_home.as_deref());
    }

    pub(super) fn finish(
        self,
        recorded_from: Option<i64>,
        turns_lost: i64,
        recording: Recording,
    ) -> Report {
        let mut groups: Vec<_> = self
            .groups
            .into_iter()
            .map(|(key, group)| Group {
                key,
                provider: group.provider.get(),
                owner: group.owner.get(),
                account_home: group.account_home.get(),
                used: group.sum.finish(),
            })
            .collect();
        groups.sort_by(|a, b| {
            let size = |group: &Group| (group.used.total_tokens, group.used.turns);
            size(b).cmp(&size(a)).then_with(|| a.key.cmp(&b.key))
        });
        let more_groups = groups
            .len()
            .saturating_sub(self.query.limit.min(MAX_GROUPS));
        groups.truncate(groups.len() - more_groups);
        let time = |ms: i64| Timestamp::from_millisecond(ms).unwrap_or(self.query.since);
        Report {
            since: self.query.since,
            until: self.query.until,
            by: self.query.by.as_str(),
            bucket: if self.hourly { "hour" } else { "day" },
            totals: self.totals.finish(),
            groups,
            more_groups,
            series: (self.starts.iter().zip(self.series))
                .map(|(start, sum)| Bucket {
                    start: time(*start),
                    used: sum.finish(),
                })
                .collect(),
            recorded_from: recorded_from.map(time),
            turns_lost: u64::try_from(turns_lost).unwrap_or(0),
            recording,
        }
    }
}

/// Where each hour or day of the span begins. The first can begin before the
/// span does. A day a clock changes in is as long as that day is.
pub(super) fn starts(
    since: Timestamp,
    until: Timestamp,
    time_zone: &TimeZone,
    hourly: bool,
) -> Result<Vec<i64>> {
    let out_of_range =
        |_| AgentHostError::InvalidRequest("the report's time is out of range".to_owned());
    let unit = if hourly { Unit::Hour } else { Unit::Day };
    let since = since.to_zoned(time_zone.clone());
    let floor = jiff::ZonedRound::new()
        .smallest(unit)
        .mode(jiff::RoundMode::Floor);
    let mut at = since.round(floor).map_err(out_of_range)?;
    let mut starts = Vec::new();
    while at.timestamp() < until {
        starts.push(at.timestamp().as_millisecond());
        let step = if hourly { 1.hour() } else { 1.day() };
        at = at.checked_add(step).map_err(out_of_range)?;
    }
    Ok(starts)
}

impl Use {
    /// Input, cached input included.
    #[must_use]
    pub fn all_input(&self) -> Option<u64> {
        sum(
            self.input_tokens,
            sum(self.cache_read_tokens, self.cache_write_tokens),
        )
    }
}
