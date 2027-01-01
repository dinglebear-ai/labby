//! config.toml settings whose value is held by a variable in `.env`.
//!
//! The variable wins over config.toml, so a change goes to the file that holds
//! the value. Only a variable from outside `.env` cannot be changed here.

use std::path::Path;
use std::time::SystemTime;

use serde_json::Value;

use super::{
    SettingsApplyMode, SettingsBackend, SettingsControl, SettingsFieldSpec, SettingsRisk,
    SettingsUpdateEntry, config_patch_for_field, env_file_value_by_name, env_override_value,
    invalid_field, settings_fields_by_key,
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

/// Settings whose variable adds to config.toml instead of replacing it: the
/// names of both lists count, and the SDK is installed if either file says so.
const ADD_UP: [&str; 2] = ["mcp.allowed_hosts", "setup.install_android_sdk"];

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
    let value = env_override_value(field, raw);
    if !ADD_UP.contains(&field.key) {
        return value;
    }
    match (in_config(), value) {
        (Value::Array(mut all), Value::Array(more)) => {
            for name in more {
                if !all.contains(&name) {
                    all.push(name);
                }
            }
            Value::Array(all)
        }
        (config, _) if field.control == SettingsControl::Bool => {
            Value::Bool(crate::config::env_flag_is_on(raw) || config == Value::Bool(true))
        }
        (_, value) => value,
    }
}

/// Say of each setting that a variable holds that it needs a restart: Labby
/// reads its environment only when it starts.
pub(in crate::dispatch::setup) fn mark_restarts(
    env_path: &Path,
    fields: &mut [SettingsFieldSpec],
) -> Result<(), ToolError> {
    use crate::dispatch::helpers::env_non_empty;

    for field in fields {
        let held = holder(env_path, field)?.is_some()
            || field.env_override.and_then(env_non_empty).is_some();
        if held && field.apply_mode != SettingsApplyMode::ReadOnly {
            field.apply_mode = SettingsApplyMode::Restart;
            field.risk = SettingsRisk::Restart;
        }
    }
    Ok(())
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
        }
        // Labby takes an empty variable for one that is not set.
        .filter(|value| !value.is_empty());
        let previous = crate::config::config_json_value_for_path(cfg, field.key);
        if value.is_none() || ADD_UP.contains(&field.key) && !previous.is_null() {
            // Nothing in config.toml may take the place of a value that is
            // removed, or add to what was saved.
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

/// A write that failed.
#[derive(Debug)]
pub(in crate::dispatch::setup) struct Failed {
    pub(in crate::dispatch::setup) error: ToolError,
    /// Some of the changes may be in the file.
    pub(in crate::dispatch::setup) wrote: bool,
}

/// `seen` is when the file had last changed before its old values were checked;
/// a file that changed since is left alone.
pub(in crate::dispatch::setup) fn write(
    env_path: &Path,
    changes: &[Change],
    seen: Option<SystemTime>,
) -> Result<(), Failed> {
    let failed = |error: env_merge::MergeError, before: bool| Failed {
        wrote: before || error.may_have_written(),
        error: crate::dispatch::setup::dispatch::map_merge_err(error),
    };
    let mut wrote = false;
    let set: Vec<_> = changes
        .iter()
        .filter_map(|change| Some(EnvEntry::new(&change.name, change.value.clone()?)))
        .collect();
    let mut expected = seen;
    if !set.is_empty() {
        let request = MergeRequest {
            entries: set,
            force: true,
            expected_mtime: expected,
        };
        env_merge::merge(env_path, request).map_err(|error| failed(error, wrote))?;
        wrote = true;
        expected = snapshot_mtime(env_path);
    }
    for change in changes.iter().filter(|change| change.value.is_none()) {
        env_merge::remove_key_if_unchanged(env_path, &change.name, expected)
            .map_err(|error| failed(error, wrote))?;
        wrote = true;
        expected = snapshot_mtime(env_path);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
