//! An ACP session's modes and config options as the AHP session config.
//!
//! The `session/new`, `session/load` or `session/resume` result carries the
//! agent's modes and config options. Each becomes a `sessionMutable` property
//! of the session config, `chatMutable` too since each chat has its own agent: every option under its own id, and the modes under
//! `mode`, unless an option has the id or the category `mode`. That option then
//! sets the mode and the modes are ignored. A client's `session/configChanged` goes to the agent as
//! `session/set_mode` or `session/set_config_option`, and the agent's
//! `current_mode_update` and `config_option_update` come back as server
//! `session/configChanged` values.

use ahp_types::state::SessionConfigState;
use serde_json::{Map, Value, json};

/// The property that holds the ACP mode.
pub(crate) const MODE_KEY: &str = "mode";

fn options(result: &Value) -> &[Value] {
    result
        .get("configOptions")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// A config option's id, when it can be a setting's key.
fn option_id(option: &Value) -> Option<&str> {
    option
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.len() <= MAX_ID_BYTES)
}

/// Whether the ACP result lists the config option `key`.
pub(crate) fn lists(result: &Value, key: &str) -> bool {
    options(result)
        .iter()
        .any(|option| option_id(option) == Some(key))
}

/// The config option that sets the agent's mode, by its id or its category.
pub(crate) fn mode_option(result: &Value) -> Option<&str> {
    options(result)
        .iter()
        .filter(|option| {
            option.get("category").and_then(Value::as_str) == Some(MODE_KEY)
                || option_id(option) == Some(MODE_KEY)
        })
        .find_map(option_id)
}

/// The config option that sets the agent's model, by its id or its category.
pub(crate) fn model_option(result: &Value) -> Option<&str> {
    let is_model = |option: &&Value| {
        option.get("category").and_then(Value::as_str) == Some("model")
            || option_id(option) == Some("model")
    };
    options(result).iter().filter(is_model).find_map(option_id)
}

/// Put a mode the agent changed to while starting into its session result.
pub(crate) fn set_mode(result: &mut Value, mode: Value) {
    let Some(key) = mode_option(result).map(str::to_owned) else {
        if let Some(modes) = result.get_mut("modes").filter(|modes| modes.is_object()) {
            modes["currentModeId"] = mode;
        }
        return;
    };
    let option = result
        .get_mut("configOptions")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .find(|option| option_id(option) == Some(&key));
    if let Some(option) = option {
        option["currentValue"] = mode;
    }
}

/// Whether the agent's modes get their own property: not when a config option
/// sets the mode. ACP has clients then use that option and ignore the modes.
fn modes_of(result: &Value) -> Option<&Value> {
    result
        .get("modes")
        .filter(|modes| mode_option(result).is_none() && modes.is_object())
}

/// A select option's choices, flattening grouped choices.
fn choices(option: &Value) -> Vec<&Value> {
    option
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(
            |choice| match choice.get("options").and_then(Value::as_array) {
                Some(group) => group.iter().collect(),
                None => vec![choice],
            },
        )
        .collect()
}

/// Most settings a session offers, and most choices one offers. A longer list
/// is cut, and the agent's own full list stays under `_meta.acpSession`.
const MAX_SETTINGS: usize = 64;
pub(crate) const MAX_CHOICES: usize = 512;
/// Longest setting id; an option with a longer one is left out.
const MAX_ID_BYTES: usize = 128;

fn property(
    title: &str,
    description: Option<&Value>,
    values: &[&Value],
    value_key: &str,
    most: usize,
) -> Value {
    // A choice with no string value cannot be set, so it is left out.
    let mut offered: Vec<(&str, &str, &str)> = values
        .iter()
        .filter_map(|choice| {
            let value = choice.get(value_key)?.as_str()?;
            Some((
                value,
                choice.get("name").and_then(Value::as_str).unwrap_or(value),
                choice
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            ))
        })
        .collect();
    let cut = offered.len() > most;
    offered.truncate(most);
    let mut property = json!({
        "type": "string",
        "title": title,
        "description": description.and_then(Value::as_str),
        "enum": offered.iter().map(|(value, ..)| value).collect::<Vec<_>>(),
        "enumLabels": offered.iter().map(|(_, label, _)| label).collect::<Vec<_>>(),
        "sessionMutable": true,
        "chatMutable": true,
    });
    // Parallel to `enum`, so a choice the agent says nothing about is empty.
    if offered.iter().any(|(.., about)| !about.is_empty()) {
        property["enumDescriptions"] = offered.iter().map(|(.., about)| *about).collect();
    }
    if cut {
        // `sessionConfigCompletions` finds the rest.
        property["enumDynamic"] = json!(true);
    }
    property
}

/// The session config the ACP result describes; `None` when it offers neither
/// modes nor config options. An option that makes no sense is left out alone.
pub(crate) fn session_config(result: &Value) -> Option<SessionConfigState> {
    config_of(result, MAX_CHOICES)
}

/// Setting `key` with every choice the ACP result lists for it.
pub(crate) fn whole_property(
    result: &Value,
    key: &str,
) -> Option<ahp_types::state::SessionConfigPropertySchema> {
    config_of(result, usize::MAX)?.schema.properties.remove(key)
}

/// Whether the agent lists `value` for the setting `key`. One that lists no
/// choices decides for itself.
pub(crate) fn offers(result: &Value, key: &str, value: &Value) -> bool {
    whole_property(result, key).is_some_and(|property| {
        let choices = property.r#enum.unwrap_or_default();
        choices.is_empty() || choices.contains(value)
    })
}

fn config_of(result: &Value, most: usize) -> Option<SessionConfigState> {
    let mut properties = Map::new();
    let mut values = Map::new();
    if let Some(modes) = modes_of(result) {
        let available: Vec<&Value> = modes
            .get("availableModes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect();
        properties.insert(
            MODE_KEY.to_owned(),
            property("Mode", None, &available, "id", most),
        );
        if let Some(current) = modes.get("currentModeId").filter(|mode| mode.is_string()) {
            values.insert(MODE_KEY.to_owned(), current.clone());
        }
    }
    for option in options(result) {
        let Some(id) = option_id(option) else {
            continue;
        };
        if properties.len() >= MAX_SETTINGS {
            break;
        }
        let title = option.get("name").and_then(Value::as_str).unwrap_or(id);
        let description = option.get("description").and_then(Value::as_str);
        let boolean = option.get("type").and_then(Value::as_str) == Some("boolean");
        let schema = if boolean {
            json!({"type": "boolean", "title": title, "description": description, "sessionMutable": true, "chatMutable": true})
        } else {
            property(
                title,
                option.get("description"),
                &choices(option),
                "value",
                most,
            )
        };
        properties.insert(id.to_owned(), schema);
        let current = option.get("currentValue").filter(|current| {
            if boolean {
                current.is_boolean()
            } else {
                current.is_string()
            }
        });
        if let Some(current) = current {
            values.insert(id.to_owned(), current.clone());
        }
    }
    if properties.is_empty() {
        return None;
    }
    serde_json::from_value(json!({
        "schema": {"type": "object", "properties": properties},
        "values": values,
    }))
    .ok()
}

/// The config of a session with no settings.
pub(crate) fn empty() -> SessionConfigState {
    SessionConfigState {
        schema: ahp_types::state::SessionConfigSchema {
            r#type: "object".into(),
            properties: Default::default(),
            required: None,
        },
        values: Default::default(),
    }
}

/// Whether the session has setting `key` and `value` is of its type.
pub(crate) fn fits(config: &SessionConfigState, key: &str, value: &Value) -> bool {
    config
        .schema
        .properties
        .get(key)
        .is_some_and(|property| match property.r#type.as_str() {
            "boolean" => value.is_boolean(),
            "string" => value.is_string(),
            _ => true,
        })
}

/// Why `value` cannot be set for `key`, or `None` when the session offers it.
pub(crate) fn refusal(config: &SessionConfigState, key: &str, value: &Value) -> Option<String> {
    let Some(property) = config.schema.properties.get(key) else {
        return Some(format!("unknown session config property {key:?}"));
    };
    if property.session_mutable != Some(true) {
        return Some(format!(
            "session config property {key:?} is not sessionMutable"
        ));
    }
    // An agent can run with a value it does not list.
    if config.values.get(key) == Some(value) {
        return None;
    }
    if !fits(config, key, value) {
        return Some(format!(
            "session config property {key:?} takes a {}",
            property.r#type
        ));
    }
    // An agent that lists no choices, or more than the schema holds, decides
    // for itself.
    let listed = property
        .r#enum
        .as_ref()
        .filter(|choices| !choices.is_empty() && choices.len() < MAX_CHOICES);
    match listed {
        Some(choices) if !choices.contains(value) => Some(format!(
            "{value} is not one of the choices for session config property {key:?}"
        )),
        _ => None,
    }
}

/// The values the ACP result reports, as [`session_config`] keys them.
pub(crate) fn values(result: &Value) -> Map<String, Value> {
    session_config(result)
        .and_then(|config| serde_json::to_value(config.values).ok())
        .and_then(|values| values.as_object().cloned())
        .unwrap_or_default()
}

/// Whether the agent's `answer` to setting `key` to `asked` says that it took
/// it; `before` is what it had. An answer that names no value for a setting it
/// has took it, and so did one with a value that is new: what the agent settled
/// on, such as its own name for the one asked for.
pub(crate) fn took(answer: &Value, key: &str, asked: &Value, before: Option<&Value>) -> bool {
    match values(answer).get(key) {
        Some(now) => now == asked || before != Some(now),
        None => key == MODE_KEY || !answer["configOptions"].is_array() || lists(answer, key),
    }
}

/// The ACP request that sets one changed property; `result` is the agent's
/// session result, which says whether `mode` is its modes or an option.
pub(crate) fn set_request(result: &Value, key: &str, value: &Value) -> (&'static str, Value) {
    if key == MODE_KEY && modes_of(result).is_some() {
        return ("session/set_mode", json!({"modeId": value}));
    }
    match value {
        Value::Bool(flag) => (
            "session/set_config_option",
            json!({"configId": key, "type": "boolean", "value": flag}),
        ),
        _ => (
            "session/set_config_option",
            json!({"configId": key, "value": value}),
        ),
    }
}

/// The config values an ACP update reports, if it is one about them; `result`
/// gives the agent's session result, which says what setting the mode is.
pub(crate) fn update_values(
    update: &Value,
    result: impl FnOnce() -> Value,
) -> Option<Map<String, Value>> {
    match update.get("sessionUpdate").and_then(Value::as_str)? {
        "current_mode_update" => {
            let mode = update.get("currentModeId")?.clone();
            let result = result();
            let key = mode_option(&result).unwrap_or(MODE_KEY);
            Some(Map::from_iter([(key.to_owned(), mode)]))
        }
        "config_option_update" => Some(values(update)),
        _ => None,
    }
}
