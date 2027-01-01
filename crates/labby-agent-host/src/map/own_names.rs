//! What the agent calls the values it was asked for. Asked for the model
//! `large`, one can say that it has `large-2026`: a message that asks for `large`
//! again is for the model it has.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::config;

/// Most names of one setting, for an agent that lists no choices.
const MOST_NAMES: usize = 64;

/// The agent's own names for values of its settings, by setting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnNames(BTreeMap<String, Names>);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Names {
    /// The choices the agent listed last.
    choices: Vec<Value>,
    /// By the value it was asked for.
    names: BTreeMap<String, Name>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Name {
    value: Value,
    /// The agent has listed other choices since, so the value can stand for
    /// something else: it is asked for again, and this may be the answer again.
    stale: bool,
}

impl OwnNames {
    fn get(&self, key: &str, asked: &Value) -> Option<&Name> {
        self.0.get(key)?.names.get(asked.as_str()?)
    }

    /// Whether `now` is what `asked` stands for.
    pub(crate) fn same(&self, key: &str, asked: &Value, now: Option<&Value>) -> bool {
        let name = self.get(key, asked).filter(|name| !name.stale);
        now.is_some_and(|now| now == asked || name.is_some_and(|name| name.value == *now))
    }

    /// Whether the agent has answered `asked` with `now` before.
    pub(super) fn answered(&self, key: &str, asked: &Value, now: Option<&Value>) -> bool {
        let name = self.get(key, asked);
        name.is_some_and(|name| Some(&name.value) == now)
    }

    /// The value to ask for so that the agent has `own`, one of its names.
    pub(super) fn asked_for(&self, key: &str, own: &Value) -> Option<Value> {
        let mut names = self.0.get(key)?.names.iter();
        let found = names.find(|(_, name)| name.value == *own);
        found.map(|(asked, _)| Value::from(asked.as_str()))
    }

    /// The value to ask for so that the agent has `now` again: its choice for
    /// that, when `now` is no choice itself.
    pub(super) fn again(&self, key: &str, now: &Value) -> Value {
        let choices = self.0.get(key).map_or(&[][..], |names| &names.choices);
        let choice = self.asked_for(key, now).filter(|asked| {
            choices.is_empty() || !choices.contains(now) && choices.contains(asked)
        });
        choice.unwrap_or_else(|| now.clone())
    }

    /// The agent took `asked` and calls it `now`, as its answer `result` says.
    pub(super) fn note(&mut self, key: &str, asked: &Value, now: &Value, result: &Value) {
        let Some(asked) = asked.as_str() else {
            return;
        };
        if now == asked {
            if let Some(names) = self.0.get_mut(key) {
                names.names.remove(asked);
            }
            return;
        }
        self.0.entry(key.to_owned()).or_default();
        self.listed(result);
        let names = &mut self.0.entry(key.to_owned()).or_default().names;
        if names.len() < MOST_NAMES || names.contains_key(asked) {
            let name = Name {
                value: now.clone(),
                stale: false,
            };
            names.insert(asked.to_owned(), name);
        }
    }

    /// The agent listed its options.
    pub(super) fn listed(&mut self, result: &Value) {
        if !result["configOptions"].is_array() {
            return;
        }
        for (key, names) in &mut self.0 {
            let listed = config::whole_property(result, key);
            let choices = listed.and_then(|property| property.r#enum);
            let choices = choices.unwrap_or_default();
            if names.choices != choices {
                names.choices = choices;
                for name in names.names.values_mut() {
                    name.stale = true;
                }
            }
        }
    }
}
