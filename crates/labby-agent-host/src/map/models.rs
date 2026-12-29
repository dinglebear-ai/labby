//! The model a message names: the agent's settings it stands for, and why the
//! agent cannot be asked for them.
//!
//! ACP has no model for one message, only a setting of the session. So the host
//! sets that first and sends the message once the agent has it.

use ahp_types::state::{Message, ModelSelection, SessionConfigState};
use serde_json::{Map, Value, json};

use super::{OwnNames, config};

/// The key under a message's `_meta.labby` that says that the host wrote its
/// `model` down: what the agent was set to when the turn began, which nobody
/// asked for.
const RECORDED: &str = "recordedModel";

/// Whether the message's model is only what the host noted. Sent again, the
/// message goes to the model the agent has by then.
pub(crate) fn is_recorded(message: &Message) -> bool {
    let labby = message.meta.as_ref().and_then(|meta| meta.get("labby"));
    labby.is_some_and(|labby| labby[RECORDED] == true)
}

/// Note the model that a message which names none is sent with.
pub(crate) fn record(message: &mut Message, model: &str) {
    message.model = Some(ModelSelection {
        id: model.to_owned(),
        config: None,
        extra: Map::new(),
    });
    let meta = message.meta.get_or_insert_default();
    let labby = meta.entry("labby").or_insert_with(|| json!({}));
    if !labby.is_object() {
        *labby = json!({});
    }
    labby[RECORDED] = json!(true);
}

/// A client sends a message, maybe a copy of an earlier one: the model in it is
/// the one it asks for.
pub(crate) fn asked_for(message: &mut Message) {
    if let Some(labby) = message.meta.as_mut().and_then(|meta| meta.get_mut("labby"))
        && let Some(labby) = labby.as_object_mut()
    {
        labby.remove(RECORDED);
    }
}

/// The settings a message's `model` stands for, in the order they go to the
/// agent: the model first, since it can bring or reset the others. Empty when
/// the message names none. `result` is the agent's session result.
pub(super) fn settings(result: &Value, message: &Value) -> Vec<(String, Value)> {
    let Ok(message) = serde_json::from_value::<Message>(message.clone()) else {
        return Vec::new();
    };
    if is_recorded(&message) {
        return Vec::new();
    }
    let (Some(model), Some(key)) = (message.model, config::model_option(result)) else {
        return Vec::new();
    };
    let mut others: Vec<(String, Value)> = model.config.into_iter().flatten().collect();
    others.retain(|(other, _)| other != key);
    let place = |name: &str| (name == config::MODE_KEY, name.to_owned());
    others.sort_by_key(|(name, _)| place(name));
    let mut settings = vec![(key.to_owned(), json!(model.id))];
    settings.extend(others);
    settings
}

/// Why the agent cannot be set to what `model` asks for, as far as that is known
/// before it is asked. `result` is its session result, and `config` the
/// session's settings.
pub(crate) fn refusal(
    result: &Value,
    config: Option<&SessionConfigState>,
    model: &ModelSelection,
) -> Option<String> {
    let id = &model.id;
    let (Some(key), Some(config)) = (config::model_option(result), config) else {
        return Some("the agent has no model setting, so a message cannot name a model".to_owned());
    };
    let wanted = json!(id);
    let same = config.values.get(key) == Some(&wanted);
    if !same && !config::offers(result, key, &wanted) {
        return Some(format!("the agent does not offer the model {id:?}"));
    }
    let mut others: Vec<(&String, &Value)> = model.config.iter().flatten().collect();
    others.sort_by_key(|(name, _)| *name);
    others.into_iter().find_map(|(name, value)| {
        if name == key {
            return (*value != wanted).then(|| {
                format!("the message names the model {id:?}, and {value} in its settings")
            });
        }
        let listed = config.schema.properties.get(name);
        if same {
            return match listed {
                Some(_) => config::refusal(config, name, value),
                None => Some(format!(
                    "the agent has no setting {name:?} with the model {id:?}"
                )),
            };
        }
        // Another model can bring a setting and other choices.
        let takes = &listed?.r#type;
        (!config::fits(config, name, value))
            .then(|| format!("the agent's setting {name:?} takes a {takes}"))
    })
}

/// Whether `config` has all that `model` asks for. `names` are the agent's own.
pub(crate) fn has(
    result: &Value,
    config: &SessionConfigState,
    names: &OwnNames,
    model: &ModelSelection,
) -> bool {
    let key = config::model_option(result).unwrap_or("model");
    let mut others = model.config.iter().flatten();
    names.same(key, &json!(model.id), config.values.get(key))
        && others.all(|(name, value)| names.same(name, value, config.values.get(name)))
}
