//! What replayed turns used. An agent that reads a chat out again after a
//! restart gives its turns new ids and leaves out what they used, so that comes
//! from the record of token use, by the agent's own ids of a turn's messages.

use std::collections::{BTreeMap, HashMap, HashSet};

use ahp_types::state::Turn;
use serde_json::{Map, Value, json};

use super::Core;
use crate::ProviderKind;
use crate::map::TOKEN_COUNTS;
use crate::usage::{Counts, UsageRow};

impl Core {
    /// Keep what the session's earlier turns used, for when its agent reads
    /// them out.
    pub(in crate::host) fn set_past_use(&mut self, uri: &str, rows: Vec<UsageRow>) {
        if let Some(entry) = self.sessions.get_mut(uri) {
            entry.past_use = rows;
        }
    }

    /// Whether the agent of `chat` counts cached input as input too.
    pub(in crate::host) fn counts_cached_as_input(&self, chat: &str) -> bool {
        self.session_of(chat)
            .and_then(|uri| self.sessions.get(&uri))
            .is_some_and(|entry| counts_cached(entry.provider))
    }

    /// Give replayed turns what they used. `said` has the ids of the messages
    /// that the agent sent in each turn. A turn whose use is not known, or not
    /// all of it, is left without: a client then shows nothing and no wrong
    /// number.
    pub(in crate::host) fn restore_use(
        &self,
        uri: &str,
        turns: &mut [Turn],
        said: &HashMap<String, Vec<String>>,
    ) {
        let Some(entry) = self.sessions.get(uri).filter(|e| !e.past_use.is_empty()) else {
            return;
        };
        let past = Past::of(&entry.past_use);
        for turn in turns.iter_mut().filter(|turn| turn.usage.is_none()) {
            let rows = said.get(&turn.id).and_then(|said| past.rows(said));
            let used = rows.and_then(|rows| used(&rows, counts_cached(entry.provider)));
            turn.usage = used.and_then(|used| serde_json::from_value(used).ok());
        }
    }
}

/// Whether an agent counts cached input as input too.
fn counts_cached(provider: ProviderKind) -> bool {
    provider == ProviderKind::Codex
}

/// Rows by what a replayed turn can be told by.
struct Past<'a> {
    /// The turn, in its chat, that a message ended or was the last known of.
    by_message: HashMap<&'a str, (&'a str, &'a str)>,
    by_turn: HashMap<(&'a str, &'a str), Vec<&'a UsageRow>>,
}

impl<'a> Past<'a> {
    fn of(rows: &'a [UsageRow]) -> Self {
        let (mut by_message, mut by_turn) = (HashMap::new(), HashMap::<_, Vec<_>>::new());
        for row in rows {
            let Some(turn) = row.turn.as_deref() else {
                continue;
            };
            let turn = (row.chat.as_str(), turn);
            by_turn.entry(turn).or_default().push(row);
            if let Some(message) = row.message.as_deref() {
                by_message.insert(message, turn);
            }
        }
        Self {
            by_message,
            by_turn,
        }
    }

    /// The rows of the turn with these messages. It has one for each account it
    /// ran under, and more when it went on under a new id after a restart.
    /// `None` when a row also has a message from elsewhere: two turns then had
    /// one id, and which use is whose cannot be told.
    fn rows(&self, said: &[String]) -> Option<Vec<&'a UsageRow>> {
        let said: HashSet<&str> = said.iter().map(String::as_str).collect();
        let turns: HashSet<_> = said
            .iter()
            .filter_map(|message| self.by_message.get(message))
            .collect();
        let rows: Vec<_> = turns
            .into_iter()
            .flat_map(|turn| self.by_turn[turn].iter().copied())
            .collect();
        let is_its = |row: &&UsageRow| row.message.as_deref().is_none_or(|id| said.contains(id));
        (!rows.is_empty() && rows.iter().all(is_its)).then_some(rows)
    }
}

/// `usage` of a turn as its rows have it, or `None` when nothing is known for
/// sure. With `cached_in_input` the agent counts cached input as input too.
fn used(rows: &[&UsageRow], cached_in_input: bool) -> Option<Value> {
    let mut usage = Map::new();
    let mut meta = Map::new();
    let models = rows.iter().flat_map(|row| &row.models);
    if rows
        .iter()
        .all(|row| row.problem.is_none() && !row.models.is_empty())
    {
        let mut all = Counts::default();
        let mut each: BTreeMap<Option<&str>, Counts> = BTreeMap::new();
        for model in models {
            all.add(model.counts);
            each.entry(model.model.as_deref())
                .or_default()
                .add(model.counts);
        }
        let by_model: Vec<_> = each
            .into_iter()
            .map(|(model, sum)| json!({"model": model, "usage": sum.as_acp(cached_in_input)}))
            .collect();
        let all = all.as_acp(cached_in_input);
        for (from, to) in TOKEN_COUNTS {
            if let Some(count) = all.get(from) {
                usage.insert(to.to_owned(), count.clone());
            }
        }
        if let [only] = by_model.as_slice()
            && only["model"].is_string()
        {
            usage.insert("model".to_owned(), only["model"].clone());
        }
        meta.insert("tokenUsage".to_owned(), Value::Array(by_model));
    }
    let cost = rows.iter().map(|row| row.cost_micros).sum::<Option<i64>>();
    if let Some(micros) = cost {
        #[allow(clippy::cast_precision_loss)]
        let amount = micros as f64 / 1e6;
        meta.insert(
            "turnCost".to_owned(),
            json!({"amount": amount, "currency": "USD"}),
        );
    }
    if meta.is_empty() {
        return None;
    }
    usage.insert("_meta".to_owned(), Value::Object(meta));
    Some(Value::Object(usage))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{ModelUse, Problem, TurnState};

    fn row(turn: &str, message: &str, model: &str, cost: Option<i64>) -> UsageRow {
        UsageRow {
            machine: "here".into(),
            id: format!("{turn}-{message}"),
            rev: 1,
            owner: "alice".into(),
            session: "s1".into(),
            chat: "ahp-chat:/s1".into(),
            turn: Some(turn.into()),
            message: Some(message.into()),
            subagent: false,
            provider: "codex".into(),
            account: None,
            account_home: None,
            pool: None,
            started_ms: 0,
            updated_ms: 0,
            state: TurnState::Ended,
            problem: None,
            cost_micros: cost,
            models: vec![ModelUse {
                model: Some(model.into()),
                counts: Counts {
                    input: Some(10),
                    cache_read: Some(90),
                    output: Some(5),
                    ..Counts::default()
                },
            }],
        }
    }

    fn found(rows: &[UsageRow], said: &[&str], cached_in_input: bool) -> Option<Value> {
        let said: Vec<_> = said.iter().map(|id| (*id).to_owned()).collect();
        used(&Past::of(rows).rows(&said)?, cached_in_input)
    }

    #[test]
    fn a_turn_adds_up_over_its_accounts_and_the_restart_it_went_on_after() {
        let rows = [
            row("t1", "a", "big", Some(100_000)),
            row("t1", "b", "big", Some(200_000)),
            row("after", "c", "small", Some(200_000)),
            row("other", "d", "big", Some(900_000)),
        ];
        let used = found(&rows, &["a", "b", "c"], false).unwrap();
        assert_eq!(
            (&used["inputTokens"], &used["outputTokens"]),
            (&json!(30), &json!(15))
        );
        assert_eq!(used["cacheReadTokens"], 270);
        assert_eq!(used["_meta"]["turnCost"]["amount"], 0.5);
        assert_eq!(used["_meta"]["tokenUsage"].as_array().unwrap().len(), 2);
        assert_eq!(used["model"], Value::Null, "it ran on two");
        // An agent that counts cached input as input still does.
        let used = found(&rows, &["d"], true).unwrap();
        assert_eq!(
            (&used["inputTokens"], &used["model"]),
            (&json!(100), &json!("big"))
        );
    }

    #[test]
    fn what_is_not_known_for_sure_is_left_out() {
        let mut rows = [
            row("t1", "a", "big", Some(1)),
            row("t1", "b", "big", None),
            row("t2", "c", "big", None),
        ];
        assert_eq!(found(&rows, &["never seen"], false), None);
        // Two turns that had one id.
        assert_eq!(found(&rows, &["a"], false), None);
        let used = found(&rows, &["a", "b"], false).unwrap();
        assert_eq!(used["_meta"].get("turnCost"), None, "part of it has none");
        rows[2].problem = Some(Problem::Unreadable);
        assert_eq!(found(&rows, &["c"], false), None);
        rows[2].cost_micros = Some(0);
        let used = found(&rows, &["c"], false).unwrap();
        assert_eq!(
            (
                used.get("inputTokens"),
                &used["_meta"]["turnCost"]["amount"]
            ),
            (None, &json!(0.0))
        );
    }
}
