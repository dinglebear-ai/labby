//! What runs now, in memory. Everything here is quick and cannot fail, since
//! it runs while a chat's update is on its way to clients.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::activity;
use super::counts::{self, Counts, ModelUse, all_zero};
use super::row::{MAX_MICROS, Problem, TurnState, UsageRow};
use crate::{AccountId, OwnerId, ProviderKind};

/// Rows kept in memory. Only ones that could not be saved add up to this many.
pub(super) const MAX_ROWS: usize = 10_000;
/// Ended turns kept for a report that comes late, such as the last call of a
/// turn a person stopped.
const MAX_ENDED: usize = 1_000;
/// Use reported between turns goes to the turn before it for this long.
const AFTER_TURN_MS: i64 = 10 * 60 * 1000;
/// A stretch of use between turns gets a new row after this long, so that it
/// shows at about the time it was used.
const BETWEEN_TURNS_MS: i64 = 60 * 60 * 1000;
/// Longest id of an agent's message that is kept.
const MAX_ID: usize = 512;
/// How far a turn's cost may be outside of what its tokens can cost, for what
/// an agent does beside them, such as a search.
const PRICE_SLACK: f64 = 1.4;
/// Fast mode costs this many times as much, and nothing says which turns ran
/// in it: neither this one nor those that a price was learned from.
const FAST_MODE: f64 = 2.0;
/// Chats whose last cost reading is kept in memory.
const MAX_COSTS: usize = 20_000;

/// Whose turn something is about, as the host knows it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place<'a> {
    pub(crate) owner: &'a OwnerId,
    pub(crate) provider: ProviderKind,
    pub(crate) account: Option<&'a AccountId>,
    /// The session's id, which is what a person calls a chat.
    pub(crate) session: &'a str,
    /// The conversation's address: the session's own or a subagent's.
    pub(crate) chat: &'a str,
    pub(crate) subagent: bool,
    pub(crate) turn: Option<&'a str>,
    /// The model in the session's settings.
    pub(crate) model: Option<&'a str>,
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    Complete,
    /// A person stopped it. The agent answers its prompt after this.
    Cancelled,
    Failed,
    /// It failed before the agent did anything.
    NeverRan,
    /// The person wrote on, so the same prompt goes on in a new turn.
    Steered,
}

/// The highest cost a session has reported, which each new one is held
/// against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct CostReading {
    pub(super) micros: i64,
    pub(super) at_ms: i64,
    /// What the running agent can have counted `micros` from, each from the
    /// lowest to the highest. Empty when that is not known.
    ///
    /// Claude goes on from the total it saved when it last stopped. One that
    /// was killed saved none, so the next starts where that one did. Versions
    /// before 2.1.300 or so always start from zero.
    #[serde(default)]
    pub(super) starts: Vec<(i64, i64)>,
}

impl CostReading {
    /// What an agent that starts after this one and says `micros` can have
    /// started from.
    fn next_starts(&self, micros: i64) -> Vec<(i64, i64)> {
        let mut starts = self.starts.clone();
        if starts.is_empty() {
            starts.push((0, self.micros));
        }
        starts.extend([(self.micros, self.micros), (0, 0)]);
        starts.retain(|(least, _)| *least <= micros);
        for (_, most) in &mut starts {
            *most = micros.min(*most);
        }
        starts.sort_unstable();
        starts.dedup();
        starts
    }
}

/// A turn whose cost is told once its tokens are known, because its agent
/// started anew.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NewAgent {
    /// Its newest total.
    micros: i64,
    starts: Vec<(i64, i64)>,
}

/// Turns whose use is lost for good.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Lost {
    pub(super) id: String,
    pub(super) owner: String,
    pub(super) at_ms: i64,
    pub(super) turns: i64,
}

/// What waits to be saved.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Batch {
    pub(super) rows: Vec<UsageRow>,
    pub(super) costs: BTreeMap<String, CostReading>,
    pub(super) lost: Vec<Lost>,
    pub(super) activity: activity::Batch,
}

impl Batch {
    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
            && self.costs.is_empty()
            && self.lost.is_empty()
            && self.activity.is_empty()
    }
}

struct Segment {
    row: UsageRow,
    /// The pool was looked up, or there is none to look up.
    pool_known: bool,
    /// Part of its cost could not be told from what came before it.
    cost_unknown: bool,
    /// The cost of a new agent, until the turn's tokens tell what it is of.
    new_agent: Option<NewAgent>,
    /// The log says already that its use is not known.
    reported_missing: bool,
}

type Prices = HashMap<Option<String>, (f64, f64)>;

#[derive(Default)]
pub(super) struct Recorder {
    machine: String,
    segments: HashMap<String, Segment>,
    /// The newest row of each turn, by chat and turn.
    by_turn: HashMap<(String, Option<String>), String>,
    /// The newest row of each chat.
    last: HashMap<String, String>,
    /// Ended rows, oldest first.
    ended: VecDeque<String>,
    /// Sessions whose agent reports each model call by itself. The totals it
    /// gives at the end of a prompt are then those calls again.
    by_call: HashSet<String>,
    costs: HashMap<String, CostReading>,
    /// Sessions whose Claude started and gave no cost yet.
    restarted: HashSet<String>,
    /// Sessions whose running Claude had a subagent. In the first turn after
    /// a start it does not say what those used, and its total has it.
    had_subagents: HashSet<String>,
    /// The least and the most a token of uncached input can cost by model, in
    /// micros.
    prices: Prices,
    dirty_rows: HashSet<String>,
    dirty_costs: HashSet<String>,
    lost: Vec<Lost>,
    /// How turns go.
    pub(super) activity: activity::Recorder,
}

impl Recorder {
    pub(super) fn new(machine: String) -> Self {
        Self {
            machine,
            ..Self::default()
        }
    }

    // ── What the host tells ────────────────────────────────────────────

    /// A session with no history began, so its first cost is all its own.
    pub(super) fn fresh(&mut self, session: &str, now: i64) {
        let zero = CostReading {
            micros: 0,
            at_ms: now,
            starts: vec![(0, 0)],
        };
        self.costs.entry(session.to_owned()).or_insert(zero);
        self.dirty_costs.insert(session.to_owned());
        self.trim_costs();
    }

    /// A session's Claude started, for the first time or again.
    pub(super) fn restarted(&mut self, session: &str) {
        self.restarted.insert(session.to_owned());
        self.had_subagents.remove(session);
    }

    pub(super) fn started(&mut self, at: &Place<'_>, now: i64) {
        if at.subagent && at.provider == ProviderKind::Claude {
            self.had_subagents.insert(at.session.to_owned());
        }
        // What Claude's subagents use comes with the turn that runs them.
        if at.turn.is_none() || (at.subagent && at.provider == ProviderKind::Claude) {
            return;
        }
        // A chat runs one turn at a time.
        if let Some(id) = self.last.get(at.chat).cloned()
            && self.segments.get(&id).is_some_and(|open| {
                open.row.state == TurnState::Open && open.row.turn.as_deref() != at.turn
            })
        {
            self.end(&id, Ending::Complete, now);
        }
        let id = self.segment(at, now);
        self.change(&id, now, |segment| {
            // A turn that goes on after an error, or that was sent again.
            segment.row.state = TurnState::Open;
        });
    }

    pub(super) fn ended(&mut self, at: &Place<'_>, how: Ending, now: i64) {
        let key = (at.chat.to_owned(), at.turn.map(str::to_owned));
        if let Some(id) = self.by_turn.get(&key).cloned() {
            self.end(&id, how, now);
        }
    }

    /// One model call's tokens.
    pub(super) fn call(&mut self, at: &Place<'_>, model: Option<&str>, usage: &Value, now: i64) {
        self.by_call.insert(at.session.to_owned());
        let id = self.segment(at, now);
        match Counts::read(usage) {
            Ok(counts) => self.count(&id, &[(model.or(at.model), counts)], now),
            Err(why) => self.missing(&id, Problem::Unreadable, why, now),
        }
    }

    /// The answer to a prompt, with what all of it used. `stopped` when it
    /// did not end by itself.
    pub(super) fn answered(&mut self, at: &Place<'_>, result: &Value, stopped: bool, now: i64) {
        let id = self.segment(at, now);
        let read = counts::of_prompt(result, at.model);
        if self.by_call.contains(at.session) {
            // A turn that called no model used nothing, and one that was
            // stopped in its first call used something nobody knows.
            let counted = self
                .segments
                .get(&id)
                .is_some_and(|one| one.row.is_counted());
            if counted {
                // Codex counts each call without its model, and names it here.
                if let Ok(models) = &read
                    && let [(Some(model), _)] = models.as_slice()
                {
                    self.name_model(&id, model, now);
                }
                return;
            }
            let none = read.is_ok_and(|models| all_zero(&models));
            if none && !stopped {
                self.count(&id, &[(at.model, Counts::ZERO)], now);
            } else {
                let why = "the agent reported no model call for it";
                self.missing(&id, Problem::NotReported, why, now);
            }
            return;
        }
        match read {
            Ok(models) if stopped && all_zero(&models) => {
                let why = "it was stopped before the agent counted its use";
                self.missing(&id, Problem::NotReported, why, now);
            }
            Ok(models) => {
                let models: Vec<_> = models
                    .iter()
                    .map(|(model, counts)| (model.as_deref(), *counts))
                    .collect();
                self.count(&id, &models, now);
            }
            Err(why) => {
                let given = result.get("usage").is_some_and(Value::is_object)
                    || result.pointer("/_meta/quota").is_some();
                let problem = if given {
                    Problem::Unreadable
                } else {
                    Problem::NotReported
                };
                self.missing(&id, problem, why, now);
            }
        }
    }

    /// What was counted in the row `id` without a model was `model`'s.
    fn name_model(&mut self, id: &str, model: &str, now: i64) {
        let unnamed = |segment: &Segment| segment.row.models.iter().any(|one| one.model.is_none());
        if !self.segments.get(id).is_some_and(unnamed) {
            return;
        }
        self.change(id, now, |segment| {
            for one in std::mem::take(&mut segment.row.models) {
                let name = one.model.as_deref().unwrap_or(model);
                counts::add_model(&mut segment.row.models, Some(name), one.counts);
            }
        });
    }

    /// The last message the agent sent in a turn, by the agent's id. Only
    /// noted for a turn that has a row.
    pub(super) fn said(&mut self, at: &Place<'_>, message: &str, now: i64) {
        let key = (at.chat.to_owned(), at.turn.map(str::to_owned));
        let Some(id) = self.by_turn.get(&key).cloned() else {
            return;
        };
        let known = |one: &Segment| one.row.message.as_deref() == Some(message);
        if at.turn.is_none() || message.len() > MAX_ID || self.segments.get(&id).is_none_or(known) {
            return;
        }
        self.change(&id, now, |segment| {
            segment.row.message = Some(message.to_owned());
        });
    }

    /// What the session has cost so far.
    pub(super) fn cost(&mut self, at: &Place<'_>, cost: &Value, now: i64) {
        let is_usd = cost
            .get("currency")
            .and_then(Value::as_str)
            .is_none_or(|currency| currency.eq_ignore_ascii_case("usd"));
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let micros = cost
            .get("amount")
            .and_then(Value::as_f64)
            .filter(|amount| is_usd && (0.0..=MAX_MICROS as f64 / 1e6).contains(amount))
            .map(|amount| (amount * 1e6).round() as i64);
        let Some(micros) = micros else {
            tracing::debug!(
                surface = "agent_host",
                session = at.session,
                "a chat's cost was not in US dollars or made no sense, so it is not recorded"
            );
            return;
        };
        let reading = self.costs.get(at.session).cloned();
        let before = reading.as_ref().map(|reading| reading.micros);
        if micros == 0 && before != Some(0) {
            // An agent that crashed says so before it has read its history.
            return;
        }
        let new_agent = self.restarted.remove(at.session)
            && at.provider == ProviderKind::Claude
            && before.is_some_and(|before| before > 0);
        if before == Some(micros) && micros > 0 && !new_agent {
            return;
        }
        let starts = match &reading {
            // Its history cost something too, and how much is not known.
            None => vec![(0, micros)],
            Some(reading) if new_agent => reading.next_starts(micros),
            // Below the last one, the agent counts from zero again.
            Some(reading) if micros < reading.micros => vec![(0, 0)],
            Some(reading) => reading.starts.clone(),
        };
        if before != Some(micros) || new_agent {
            // Always later than the one before, also after the clock was set
            // back, or the store would keep the older one.
            let last = reading.as_ref().map(|reading| reading.at_ms);
            let at_ms = last.map_or(now, |last| now.max(last.saturating_add(1)));
            let reading = CostReading {
                micros,
                at_ms,
                starts: starts.clone(),
            };
            self.costs.insert(at.session.to_owned(), reading);
            self.dirty_costs.insert(at.session.to_owned());
            self.trim_costs();
        }
        let id = self.segment(at, now);
        self.change(&id, now, |segment| match before {
            None => {
                segment.cost_unknown = true;
                segment.row.cost_micros = None;
            }
            _ if segment.cost_unknown => {}
            _ if new_agent => segment.new_agent = Some(NewAgent { micros, starts }),
            _ if let Some(new_agent) = &mut segment.new_agent => new_agent.micros = micros,
            Some(before) => {
                let spent = if micros < before {
                    micros
                } else {
                    micros - before
                };
                let cost = segment.row.cost_micros.unwrap_or(0).saturating_add(spent);
                segment.row.cost_micros = Some(cost.min(MAX_MICROS));
            }
        });
    }

    /// Tell a new agent's cost from its turn's tokens, and learn from the other
    /// turns what tokens cost.
    fn price(&mut self, id: &str) {
        let Some(segment) = self.segments.get_mut(id) else {
            return;
        };
        let Some(new_agent) = segment.new_agent.take() else {
            self.learn_price(id);
            return;
        };
        let row = &mut segment.row;
        let before = row.cost_micros.unwrap_or(0);
        let mut can_cost = can_cost(&self.prices, row);
        if self.had_subagents.contains(&row.session) {
            can_cost.1 = f64::INFINITY;
        }
        #[allow(clippy::cast_precision_loss)]
        let fits = |(least, most): &(i64, i64)| {
            let spent = |start: &i64| before.saturating_add(new_agent.micros - start) as f64;
            spent(most) <= can_cost.1 && spent(least) >= can_cost.0
        };
        let mut starts = new_agent.starts;
        if starts.len() > 1 {
            starts.retain(fits);
        }
        // More than one would be a guess that looks certain.
        let start = match starts.as_slice() {
            [(least, most)] if least == most => Some(*least),
            _ => None,
        };
        let Some(start) = start else {
            segment.cost_unknown = true;
            row.cost_micros = None;
            tracing::info!(
                surface = "agent_host",
                session = %row.session,
                turn = row.turn.as_deref(),
                "the chat's agent started again and may have lost count of its cost, so this turn's cost shows as unknown; later turns are counted"
            );
            return;
        };
        let cost = before.saturating_add(new_agent.micros - start);
        row.cost_micros = Some(cost.min(MAX_MICROS));
        if let Some(reading) = self.costs.get_mut(&row.session) {
            reading.starts = starts;
            self.dirty_costs.insert(row.session.clone());
        }
    }

    fn learn_price(&mut self, id: &str) {
        if let Some(segment) = self.segments.get(id)
            && !segment.cost_unknown
        {
            learn(&mut self.prices, &segment.row);
        }
    }

    /// Learn what tokens cost from turns of earlier runs.
    pub(super) fn load_prices(&mut self, rows: &[UsageRow]) {
        for row in rows {
            learn(&mut self.prices, row);
        }
    }

    // ── Rows ───────────────────────────────────────────────────────────

    /// The row that use at `at` belongs to, made when there is none.
    fn segment(&mut self, at: &Place<'_>, now: i64) -> String {
        let account = at.account.map(AccountId::as_str);
        let same_account = |segment: &Segment| segment.row.account.as_deref() == account;
        let key = (at.chat.to_owned(), at.turn.map(str::to_owned));
        if let Some(id) = self.by_turn.get(&key).cloned()
            && let Some(segment) = self.segments.get(&id)
        {
            let is_recent = at.turn.is_some() || now - segment.row.started_ms < BETWEEN_TURNS_MS;
            if same_account(segment) && is_recent {
                return id;
            }
            if at.turn.is_some() && segment.row.state == TurnState::Open {
                // The chat moved to another account, and the turn goes on there.
                self.end(&id, Ending::Steered, now);
            } else if at.turn.is_none() {
                self.end(&id, Ending::Complete, now);
            }
        } else if at.turn.is_none()
            && let Some(id) = self.last.get(at.chat)
            && self.segments.get(id).is_some_and(|segment| {
                same_account(segment)
                    && segment.row.turn.is_some()
                    && now - segment.row.updated_ms < AFTER_TURN_MS
            })
        {
            return id.clone();
        }
        let id = uuid::Uuid::new_v4().to_string();
        let row = UsageRow {
            machine: self.machine.clone(),
            id: id.clone(),
            rev: 0,
            owner: at.owner.as_str().to_owned(),
            session: at.session.to_owned(),
            chat: at.chat.to_owned(),
            turn: at.turn.map(str::to_owned),
            message: None,
            subagent: at.subagent,
            provider: at.provider.as_str().to_owned(),
            account: account.map(str::to_owned),
            account_home: None,
            pool: None,
            started_ms: now,
            updated_ms: now,
            state: TurnState::Open,
            problem: None,
            cost_micros: None,
            models: Vec::new(),
        };
        let segment = Segment {
            pool_known: row.account.is_none(),
            row,
            cost_unknown: false,
            new_agent: None,
            reported_missing: false,
        };
        self.segments.insert(id.clone(), segment);
        self.by_turn.insert(key, id.clone());
        self.last.insert(at.chat.to_owned(), id.clone());
        self.make_room(now);
        id
    }

    fn change(&mut self, id: &str, now: i64, change: impl FnOnce(&mut Segment)) {
        if let Some(segment) = self.segments.get_mut(id) {
            change(segment);
            segment.row.rev += 1;
            segment.row.updated_ms = now.max(segment.row.started_ms);
            self.dirty_rows.insert(id.to_owned());
        }
    }

    fn count(&mut self, id: &str, models: &[(Option<&str>, Counts)], now: i64) {
        self.change(id, now, |segment| {
            for (model, counts) in models {
                counts::add_model(&mut segment.row.models, *model, *counts);
            }
            if segment.row.problem == Some(Problem::NotReported) {
                segment.row.problem = None;
            }
            if segment.row.state == TurnState::Void {
                segment.row.state = TurnState::Ended;
            }
        });
        self.price(id);
    }

    fn missing(&mut self, id: &str, problem: Problem, why: &str, now: i64) {
        self.change(id, now, |segment| {
            let row = &mut segment.row;
            if problem == Problem::NotReported && row.is_counted() {
                return;
            }
            if !std::mem::replace(&mut segment.reported_missing, true) {
                tracing::warn!(
                    surface = "agent_host",
                    session = %row.session,
                    turn = row.turn.as_deref(),
                    provider = %row.provider,
                    reason = problem.as_str(),
                    why,
                    "a turn's token use is not known, so it shows as unknown; the chat is not affected"
                );
            }
            row.problem = Some(problem);
            if row.state == TurnState::Void {
                row.state = TurnState::Ended;
            }
        });
    }

    fn end(&mut self, id: &str, how: Ending, now: i64) {
        let Some(segment) = self.segments.get(id) else {
            return;
        };
        if segment.row.state != TurnState::Open {
            return;
        }
        let used = segment.row.is_counted() || segment.row.cost_micros.is_some_and(|cost| cost > 0);
        if !used && matches!(how, Ending::Steered | Ending::NeverRan) {
            self.change(id, now, |segment| segment.row.state = TurnState::Void);
        } else {
            self.change(id, now, |segment| segment.row.state = TurnState::Ended);
            // The answer to a stopped prompt is still to come.
            if !used && how != Ending::Cancelled && segment_turn(&self.segments, id) {
                let why = "the turn ended and the agent did not say what it used";
                self.missing(id, Problem::NotReported, why, now);
            }
        }
        self.ended.push_back(id.to_owned());
    }

    // ── Saving ─────────────────────────────────────────────────────────

    /// The last cost of sessions from before this start, for those that have
    /// reported none since.
    pub(super) fn load_costs(&mut self, costs: impl IntoIterator<Item = (String, CostReading)>) {
        for (session, saved) in costs {
            let reading = self
                .costs
                .entry(session.clone())
                .or_insert_with(|| saved.clone());
            if *reading != saved && reading.at_ms <= saved.at_ms {
                // Newer all the same: the clock was ahead in the last run.
                reading.at_ms = saved.at_ms.saturating_add(1);
                self.dirty_costs.insert(session);
            }
        }
    }

    /// Rows whose account has not been looked up, saved or not: its pool, and
    /// the Labby that lent it.
    pub(super) fn without_pool(&self) -> Vec<(String, OwnerId, AccountId)> {
        self.segments
            .values()
            .filter(|segment| !segment.pool_known)
            .filter_map(|segment| {
                let account = segment.row.account.clone()?;
                let owner = OwnerId::new(segment.row.owner.clone());
                Some((segment.row.id.clone(), owner, AccountId::new(account)))
            })
            .collect()
    }

    pub(super) fn set_pool(&mut self, id: &str, pool: Option<String>, home: Option<String>) {
        if let Some(segment) = self.segments.get_mut(id) {
            segment.pool_known = true;
            if segment.row.pool != pool || segment.row.account_home != home {
                segment.row.pool = pool;
                segment.row.account_home = home;
                // It can be saved already without.
                segment.row.rev += 1;
                self.dirty_rows.insert(id.to_owned());
            }
        }
    }

    /// Ids of the rows in memory.
    pub(super) fn live(&self) -> HashSet<String> {
        self.segments.keys().cloned().collect()
    }

    pub(super) fn waiting(&self) -> usize {
        self.dirty_rows.len() + self.activity.waiting()
    }

    pub(super) fn batch_is_empty(&self) -> bool {
        self.dirty_rows.is_empty()
            && self.dirty_costs.is_empty()
            && self.lost.is_empty()
            && self.activity.batch_is_empty()
    }

    /// What is not saved yet. It stays until [`Self::saved`].
    pub(super) fn batch(&self) -> Batch {
        Batch {
            rows: self
                .dirty_rows
                .iter()
                .filter_map(|id| self.segments.get(id))
                .map(|segment| segment.row.clone())
                .collect(),
            costs: self
                .dirty_costs
                .iter()
                .filter_map(|session| Some((session.clone(), self.costs.get(session)?.clone())))
                .collect(),
            lost: self.lost.clone(),
            activity: self.activity.batch(),
        }
    }

    /// `batch` is saved. What changed since then still waits.
    pub(super) fn saved(&mut self, batch: &Batch) {
        for row in &batch.rows {
            let now = self.segments.get(&row.id).map(|segment| segment.row.rev);
            if now.is_none_or(|rev| rev == row.rev) {
                self.dirty_rows.remove(&row.id);
            }
        }
        for (session, reading) in &batch.costs {
            if self.costs.get(session).is_none_or(|now| now == reading) {
                self.dirty_costs.remove(session);
            }
        }
        self.lost.retain(|lost| !batch.lost.contains(lost));
        self.activity.saved(&batch.activity);
        while self.ended.len() > MAX_ENDED {
            let Some(id) = self.ended.pop_front() else {
                break;
            };
            if self.dirty_rows.contains(&id) {
                self.ended.push_front(id);
                break;
            }
            if self
                .segments
                .get(&id)
                .is_some_and(|segment| segment.row.state != TurnState::Open)
            {
                self.forget(&id);
            }
        }
    }

    fn forget(&mut self, id: &str) -> Option<Segment> {
        let segment = self.segments.remove(id)?;
        self.dirty_rows.remove(id);
        let key = (segment.row.chat.clone(), segment.row.turn.clone());
        if self.by_turn.get(&key).is_some_and(|newest| newest == id) {
            self.by_turn.remove(&key);
        }
        if self.last.get(&key.0).is_some_and(|newest| newest == id) {
            self.last.remove(&key.0);
        }
        Some(segment)
    }

    /// Saving has failed for so long that the oldest turns have to go. That
    /// they are gone is kept.
    fn make_room(&mut self, now: i64) {
        if self.segments.len() <= MAX_ROWS {
            return;
        }
        let oldest = self
            .segments
            .values()
            .min_by_key(|segment| segment.row.started_ms)
            .map(|segment| segment.row.id.clone());
        let Some(oldest) = oldest else {
            return;
        };
        let is_saved = !self.dirty_rows.contains(&oldest);
        let Some(gone) = self.forget(&oldest) else {
            return;
        };
        if is_saved || gone.row.state == TurnState::Void {
            return;
        }
        let owner = gone.row.owner;
        if let Some(lost) = self.lost.iter_mut().find(|lost| lost.owner == owner) {
            lost.turns += 1;
        } else {
            tracing::error!(
                surface = "agent_host",
                kept = MAX_ROWS,
                "too many turns wait to have their token use saved, so the oldest are dropped and shown as lost"
            );
            self.lost.push(Lost {
                id: uuid::Uuid::new_v4().to_string(),
                owner,
                at_ms: now,
                turns: 1,
            });
        }
    }

    fn trim_costs(&mut self) {
        if self.costs.len() <= MAX_COSTS {
            return;
        }
        let oldest = self
            .costs
            .iter()
            .filter(|(session, _)| !self.dirty_costs.contains(*session))
            .min_by_key(|(_, reading)| reading.at_ms)
            .map(|(session, _)| session.clone());
        if let Some(session) = oldest {
            self.costs.remove(&session);
        }
    }
}

fn segment_turn(segments: &HashMap<String, Segment>, id: &str) -> bool {
    segments
        .get(id)
        .is_some_and(|segment| segment.row.turn.is_some())
}

/// The least and the most that a row's tokens can cost, in micros.
fn can_cost(prices: &Prices, row: &UsageRow) -> (f64, f64) {
    let (mut least, mut most) = (0.0, 0.0);
    for one in &row.models {
        let weight = one.counts.weight();
        if weight.1 > 0.0 {
            // Without a price it can be anything.
            let price = prices.get(&one.model);
            let price = price.copied().unwrap_or((0.0, f64::INFINITY));
            least += price.0 * weight.0;
            most += price.1 * weight.1;
        }
    }
    let slack = PRICE_SLACK * FAST_MODE;
    (least / slack, most * slack)
}

/// Learn what a model's tokens cost from a turn that used hardly any other.
/// What was learned before still holds: a model can have more than one price.
#[allow(clippy::cast_precision_loss)]
fn learn(prices: &mut Prices, row: &UsageRow) {
    let all: f64 = row.models.iter().map(|one| one.counts.weight().1).sum();
    let most = |one: &&ModelUse| one.counts.weight().1 > all * 0.98;
    if row.provider == ProviderKind::Claude.as_str()
        && let Some(cost) = row.cost_micros.filter(|cost| *cost > 0)
        && let Some(one) = row.models.iter().find(most)
    {
        let weight = one.counts.weight();
        let (least, most) = (cost as f64 / weight.1, cost as f64 / weight.0);
        let price = prices.entry(one.model.clone()).or_insert((least, most));
        *price = (price.0.min(least), price.1.max(most));
    }
}
