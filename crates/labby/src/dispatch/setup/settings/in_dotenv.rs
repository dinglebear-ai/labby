//! config.toml settings whose value is held by a variable in `.env`.
//!
//! The variable wins over config.toml, so a change goes to the file that holds
//! the value. Only a variable from outside `.env` cannot be changed here.

use std::path::Path;

use serde_json::Value;

use super::{
    SettingsBackend, SettingsFieldSpec, SettingsUpdateEntry, config_patch_for_field,
    env_file_value_by_name, env_override_value, invalid_field, settings_fields_by_key,
};
use crate::config::ConfigScalarValue;
use crate::config::env_merge::{self, EnvEntry, MergeRequest, snapshot_mtime};
use crate::dispatch::error::ToolError;
use crate::dispatch::setup::SetupCaller;

/// Where the variable that wins over a config.toml setting comes from.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Holder {
    /// A service manager, a container or a shell.
    Outside(&'static str, String),
    Dotenv(&'static str, String),
}

pub(super) fn holder(
    env_path: &Path,
    field: &SettingsFieldSpec,
) -> Result<Option<Holder>, ToolError> {
    use crate::dispatch::helpers::{env_non_empty, env_set_outside_dotenv};

    let Some(name) = field.env_override else {
        return Ok(None);
    };
    if env_set_outside_dotenv(name)
        && let Some(value) = env_non_empty(name)
    {
        return Ok(Some(Holder::Outside(name, value)));
    }
    Ok(env_file_value_by_name(env_path, name)?.map(|value| Holder::Dotenv(name, value)))
}

/// The one setting whose variable adds to config.toml instead of replacing it.
const ADDS_UP: &str = "mcp.allowed_hosts";

/// What holds when a variable has the value `raw`.
pub(super) fn effective(
    cfg: &crate::config::LabConfig,
    field: &SettingsFieldSpec,
    raw: &str,
) -> Value {
    let in_config = || crate::config::config_json_value_for_path(cfg, field.key);
    if raw.is_empty() {
        return in_config();
    }
    let mut value = env_override_value(field, raw);
    if field.key == ADDS_UP
        && let (Value::Array(mut all), Value::Array(more)) = (in_config(), &value)
    {
        for name in more {
            if !all.contains(name) {
                all.push(name.clone());
            }
        }
        value = Value::Array(all);
    }
    value
}

/// One change of a variable in `.env`; `None` removes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::dispatch::setup) struct Change {
    pub(in crate::dispatch::setup) name: String,
    pub(in crate::dispatch::setup) value: Option<String>,
}

/// Split updates of config.toml settings by where their values are held: what
/// stays for config.toml, and what goes to `.env`. Checks authority and stale
/// writes for the latter.
pub(in crate::dispatch::setup) fn split(
    caller: SetupCaller,
    cfg: &crate::config::LabConfig,
    env_path: &Path,
    entries: Vec<SettingsUpdateEntry>,
) -> Result<(Vec<SettingsUpdateEntry>, Vec<Change>), ToolError> {
    let fields = settings_fields_by_key();
    let mut config = Vec::new();
    let mut dotenv = Vec::new();
    for entry in entries {
        let Some(field) = fields
            .get(entry.key.as_str())
            .filter(|field| field.backend == SettingsBackend::ConfigToml)
        else {
            config.push(entry);
            continue;
        };
        let Some(Holder::Dotenv(name, raw)) = holder(env_path, field)? else {
            config.push(entry);
            continue;
        };
        caller.ensure_may_write([name])?;
        let current = effective(cfg, field, &raw);
        if current != entry.previous {
            return Err(ToolError::InvalidParam {
                message: format!("setting `{}` changed since it was loaded", entry.key),
                param: entry.key,
            });
        }
        let value = match config_patch_for_field(field, &entry)?.value {
            ConfigScalarValue::UnsetOptional => None,
            ConfigScalarValue::Bool(value) => Some(value.to_string()),
            ConfigScalarValue::I64(value) => Some(value.to_string()),
            ConfigScalarValue::String(value) => Some(value),
            ConfigScalarValue::StringList(values) => {
                if values.iter().any(|value| value.contains(',')) {
                    return Err(invalid_field(field, "entries must not contain commas"));
                }
                Some(values.join(","))
            }
        };
        let previous = crate::config::config_json_value_for_path(cfg, field.key);
        if value.is_none() || field.key == ADDS_UP && !previous.is_null() {
            // Nothing in config.toml may take the place of a value that is
            // removed, or add to the list that was saved.
            config.push(SettingsUpdateEntry {
                previous,
                value: Value::Null,
                unset: true,
                ..entry
            });
        }
        dotenv.push(Change {
            name: name.to_owned(),
            value,
        });
    }
    Ok((config, dotenv))
}

pub(in crate::dispatch::setup) fn write(
    env_path: &Path,
    changes: &[Change],
) -> Result<(), ToolError> {
    let map = crate::dispatch::setup::dispatch::map_merge_err;
    let set: Vec<_> = changes
        .iter()
        .filter_map(|change| Some(EnvEntry::new(&change.name, change.value.clone()?)))
        .collect();
    if !set.is_empty() {
        let request = MergeRequest {
            entries: set,
            force: true,
            expected_mtime: snapshot_mtime(env_path),
        };
        env_merge::merge(env_path, request).map_err(map)?;
    }
    for change in changes.iter().filter(|change| change.value.is_none()) {
        env_merge::remove_key(env_path, &change.name).map_err(map)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
