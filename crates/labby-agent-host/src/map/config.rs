//! An ACP session's modes and config options as the AHP session config.
//!
//! The `session/new`, `session/load` or `session/resume` result carries the
//! agent's modes and config options. Each becomes a `sessionMutable` property
//! of the session config: the mode under `mode`, every option under its own
//! id. A client's `session/configChanged` goes to the agent as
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

/// Whether the agent's modes get their own property: not when a config
/// option already takes the `mode` id, as agents that offer both do.
fn modes_of(result: &Value) -> Option<&Value> {
    let taken = options(result)
        .iter()
        .any(|option| option.get("id").and_then(Value::as_str) == Some(MODE_KEY));
    result
        .get("modes")
        .filter(|modes| !taken && modes.is_object())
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

fn property(title: &str, description: Option<&Value>, values: &[&Value], value_key: &str) -> Value {
    json!({
        "type": "string",
        "title": title,
        "description": description,
        "enum": values.iter().map(|choice| &choice[value_key]).collect::<Vec<_>>(),
        "enumLabels": values.iter().map(|choice| choice.get("name").cloned().unwrap_or_else(|| choice[value_key].clone())).collect::<Vec<_>>(),
        "sessionMutable": true,
    })
}

/// The session config the ACP result describes; `None` when it offers neither
/// modes nor config options.
pub(crate) fn session_config(result: &Value) -> Option<SessionConfigState> {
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
            property("Mode", None, &available, "id"),
        );
        if let Some(current) = modes.get("currentModeId") {
            values.insert(MODE_KEY.to_owned(), current.clone());
        }
    }
    for option in options(result) {
        let Some(id) = option.get("id").and_then(Value::as_str) else {
            continue;
        };
        let title = option.get("name").and_then(Value::as_str).unwrap_or(id);
        let description = option.get("description");
        let schema = if option.get("type").and_then(Value::as_str) == Some("boolean") {
            json!({"type": "boolean", "title": title, "description": description, "sessionMutable": true})
        } else {
            property(title, description, &choices(option), "value")
        };
        properties.insert(id.to_owned(), schema);
        if let Some(current) = option.get("currentValue") {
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

/// The values the ACP result reports, as [`session_config`] keys them.
pub(crate) fn values(result: &Value) -> Map<String, Value> {
    session_config(result)
        .and_then(|config| serde_json::to_value(config.values).ok())
        .and_then(|values| values.as_object().cloned())
        .unwrap_or_default()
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

/// The config values an ACP update reports, if it is one about them.
pub(crate) fn update_values(update: &Value) -> Option<Map<String, Value>> {
    match update.get("sessionUpdate").and_then(Value::as_str)? {
        "current_mode_update" => {
            let mode = update.get("currentModeId")?.clone();
            Some(Map::from_iter([(MODE_KEY.to_owned(), mode)]))
        }
        "config_option_update" => Some(values(update)),
        _ => None,
    }
}
