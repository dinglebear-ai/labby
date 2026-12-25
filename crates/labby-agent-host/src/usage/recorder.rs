//! What runs now, in memory. Everything here is quick and cannot fail, since
//! it runs while a chat's update is on its way to clients.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::counts::{self, Counts, ModelUse};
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
/// How far from what its tokens should cost a turn's cost may be when the
/// chat's total was read from a new agent, and how close is close enough to
/// take the total as going on.
const PRICE_SPREAD: f64 = 3.0;
const PRICE_NOISE: f64 = 1.25;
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct CostReading {
    pub(super) micros: i64,
    pub(super) at_ms: i64,
}

/// What a session's agent can have counted its total from, as micros. Claude
/// goes on from the total it saved when it last stopped. One that was killed
/// saved none, and versions before 2.1.300 or so always start from zero.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NewAgent {
    /// Its newest total.
    micros: i64,
    /// The last total of the one before.
    last: i64,
    /// Likeliest first.
    bases: Vec<i64>,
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
}

impl Batch {
    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.costs.is_empty() && self.lost.is_empty()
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
    /// What each session's running Claude counted its total from.
    bases: HashMap<String, i64>,
    /// What a token of uncached input costs by model, in micros.
    prices: HashMap<Option<String>, f64>,
    dirty_rows: HashSet<String>,
    dirty_costs: HashSet<String>,
    lost: Vec<Lost>,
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
        };
        self.costs.entry(session.to_owned()).or_insert(zero);
        self.dirty_costs.insert(session.to_owned());
        self.trim_costs();
    }

    /// A session's Claude started, for the first time or again.
    pub(super) fn restarted(&mut self, session: &str) {
        self.restarted.insert(session.to_owned());
    }

    pub(super) fn started(&mut self, at: &Place<'_>, now: i64) {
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
        let before = self.costs.get(at.session).copied();
        if micros == 0 && before.is_none_or(|before| before.micros > 0) {
            // An agent that crashed says so before it has read its history.
            return;
        }
        let new_agent = self.restarted.remove(at.session)
            && at.provider == ProviderKind::Claude
            && before.is_some_and(|before| before.micros > 0);
        let last = before.map_or(0, |before| before.micros);
        if before.is_some_and(|before| before.micros == micros) {
            if micros > 0 && !new_agent {
                return;
            }
        } else {
            // Always later than the one before, also after the clock was set
            // back, or the store would keep the older one.
            let at_ms = before.map_or(now, |before| now.max(before.at_ms.saturating_add(1)));
            let reading = CostReading { micros, at_ms };
            self.costs.insert(at.session.to_owned(), reading);
            self.dirty_costs.insert(at.session.to_owned());
            self.trim_costs();
        }
        let id = self.segment(at, now);
        let bases = new_agent.then(|| {
            // That of the one before, in case it was killed.
            let earlier = self.bases.get(at.session).copied();
            let mut bases: Vec<_> = [Some(last), earlier, Some(0)]
                .into_iter()
                .flatten()
                .collect();
            bases.retain(|base| *base < micros);
            bases.dedup();
            bases
        });
        self.change(&id, now, |segment| match before {
            // Its history cost something too, and how much is not known.
            None => {
                segment.cost_unknown = true;
                segment.row.cost_micros = None;
            }
            _ if segment.cost_unknown => {}
            _ if let Some(bases) = bases => {
                segment.new_agent = Some(NewAgent {
                    micros,
                    last,
                    bases,
                })
            }
            _ if let Some(new_agent) = &mut segment.new_agent => new_agent.micros = micros,
            Some(CostReading { micros: before, .. }) => {
                // Below the last one, the agent counts from zero again.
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
        let models = row.models.iter().filter(|one| one.counts.weight() > 0.0);
        let expected: Option<f64> = models
            .map(|one| Some(self.prices.get(&one.model)? * one.counts.weight()))
            .sum();
        #[allow(clippy::cast_precision_loss)]
        let expected = expected.map(|expected| expected - before as f64);
        let spent = |base: &i64| new_agent.micros - base;
        #[allow(clippy::cast_precision_loss)]
        let off = |base: &i64| match expected {
            Some(expected) if expected > 0.0 => (spent(base) as f64 / expected).ln().abs(),
            _ => f64::INFINITY,
        };
        let first = new_agent.bases.first();
        let base = if expected.is_some() {
            let nearest = || {
                let bases = new_agent.bases.iter();
                bases.min_by(|a, b| off(a).total_cmp(&off(b)))
            };
            first
                .filter(|base| off(base) <= PRICE_NOISE.ln())
                .or_else(nearest)
                .filter(|base| off(base) <= PRICE_SPREAD.ln())
        } else {
            // A model never used before. Nearly every agent goes on.
            first.filter(|base| **base == new_agent.last || **base == 0)
        };
        let Some(base) = base else {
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
        let cost = before.saturating_add(spent(base));
        row.cost_micros = Some(cost.min(MAX_MICROS));
        self.bases.insert(row.session.clone(), *base);
        if expected.is_none() {
            self.learn_price(id);
        }
    }

    fn learn_price(&mut self, id: &str) {
        if let Some(segment) = self.segments.get(id)
            && !segment.cost_unknown
        {
            learn(&mut self.prices, &segment.row);
        }
    }

    /// Learn what tokens cost from turns of earlier runs, oldest first.
    pub(super) fn load_prices(&mut self, rows: &[UsageRow]) {
        let mut prices = HashMap::new();
        for row in rows {
            learn(&mut prices, row);
        }
        for (model, price) in prices {
            self.prices.entry(model).or_insert(price);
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
            let reading = self.costs.entry(session.clone()).or_insert(saved);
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
        self.dirty_rows.len()
    }

    pub(super) fn batch_is_empty(&self) -> bool {
        self.dirty_rows.is_empty() && self.dirty_costs.is_empty() && self.lost.is_empty()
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
                .filter_map(|session| Some((session.clone(), *self.costs.get(session)?)))
                .collect(),
            lost: self.lost.clone(),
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
            self.bases.remove(&session);
        }
    }
}

fn segment_turn(segments: &HashMap<String, Segment>, id: &str) -> bool {
    segments
        .get(id)
        .is_some_and(|segment| segment.row.turn.is_some())
}

/// Learn what a model's tokens cost from a turn that used hardly any other.
#[allow(clippy::cast_precision_loss)]
fn learn(prices: &mut HashMap<Option<String>, f64>, row: &UsageRow) {
    let weight = |one: &ModelUse| one.counts.weight();
    let all: f64 = row.models.iter().map(weight).sum();
    if row.provider == ProviderKind::Claude.as_str()
        && let Some(cost) = row.cost_micros.filter(|cost| *cost > 0)
        && let Some(most) = row.models.iter().find(|one| weight(one) > all * 0.9)
    {
        prices.insert(most.model.clone(), cost as f64 / all);
    }
}

fn all_zero(models: &[(Option<String>, Counts)]) -> bool {
    models
        .iter()
        .all(|(_, counts)| counts.total().unwrap_or(0) == 0)
}
