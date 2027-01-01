//! What a change through Settings goes through before it is written.

use std::path::Path;

use serde_json::Value;

use super::record::{Change, Place, Remembered};
use crate::config::{ConfigScalarPatch, ConfigScalarValue, LabConfig};
use crate::dispatch::error::ToolError;
use crate::dispatch::setup::settings::{self, in_dotenv};

const HOST: &str = "LABBY_MCP_HTTP_HOST";
const PORT: &str = "LABBY_MCP_HTTP_PORT";
const PUBLIC_URL: &str = "LABBY_PUBLIC_URL";
const ALLOWED_HOSTS: &str = "LABBY_MCP_ALLOWED_HOSTS";

/// Where the settings are, and as they are now.
pub(in crate::dispatch::setup) struct Files<'a> {
    pub(in crate::dispatch::setup) config: &'a LabConfig,
    pub(in crate::dispatch::setup) config_path: &'a Path,
    pub(in crate::dispatch::setup) env_path: &'a Path,
}

/// Refuse a change that could only lock people out, have Labby go on answering
/// to the address it had, and remember what holds now.
pub(in crate::dispatch::setup) fn before_write(
    files: &Files<'_>,
    config: &[ConfigScalarPatch],
    env: &mut Vec<in_dotenv::Change>,
) -> Result<Remembered, ToolError> {
    let root = files.env_path.parent().unwrap_or(Path::new("."));
    super::changeable(root)?;
    let after = After { files, config, env };
    if after.changes(HOST, "mcp.host") || after.changes(PORT, "mcp.port") {
        let host = after.value(HOST, "mcp.host")?;
        let port = after
            .value(PORT, "mcp.port")?
            .and_then(|port| port.parse().ok());
        super::check_listen(host.as_deref().unwrap_or("127.0.0.1"), port.unwrap_or(8765))?;
    }
    if let Some(names) = names_with_old_address(&after)? {
        env.retain(|change| change.name != ALLOWED_HOSTS);
        env.push(in_dotenv::Change {
            name: ALLOWED_HOSTS.into(),
            value: Some(names),
        });
    }
    let waits = settings::waits_for_restart(files.env_path)?;
    let explicit = settings::explicit_config_paths(&files.config_path.to_string_lossy())?;
    let mut changes = Vec::new();
    for change in env.iter().filter(|it| waits.contains(it.name.as_str())) {
        let old = settings::env_file_value_by_name(files.env_path, &change.name)?;
        changes.push((
            Change {
                place: Place::Dotenv,
                name: change.name.clone(),
                old: old.map(Value::String),
            },
            change.value.clone().map(Value::String),
        ));
    }
    for patch in config.iter().filter(|it| waits.contains(it.path.as_str())) {
        let old = explicit
            .contains(&patch.path)
            .then(|| crate::config::config_json_value_for_path(files.config, &patch.path));
        changes.push((
            Change {
                place: Place::ConfigToml,
                name: patch.path.clone(),
                old,
            },
            json(&patch.value),
        ));
    }
    super::remember(root, changes).map_err(super::internal)
}

fn json(value: &ConfigScalarValue) -> Option<Value> {
    Some(match value {
        ConfigScalarValue::UnsetOptional => return None,
        ConfigScalarValue::Bool(value) => (*value).into(),
        ConfigScalarValue::I64(value) => (*value).into(),
        ConfigScalarValue::String(value) => value.clone().into(),
        ConfigScalarValue::StringList(values) => values.clone().into(),
    })
}

/// The settings as the change leaves them.
struct After<'a> {
    files: &'a Files<'a>,
    config: &'a [ConfigScalarPatch],
    env: &'a [in_dotenv::Change],
}

impl After<'_> {
    fn changes(&self, variable: &str, key: &str) -> bool {
        self.env.iter().any(|change| change.name == variable)
            || self.config.iter().any(|patch| patch.path == key)
    }

    /// The value now.
    fn old(&self, variable: &str, key: &str) -> Result<Option<String>, ToolError> {
        use crate::dispatch::helpers::{env_non_empty, env_set_outside_dotenv};

        // As in the server: what is set from outside wins over both files.
        if env_set_outside_dotenv(variable)
            && let Some(value) = env_non_empty(variable)
        {
            return Ok(Some(value));
        }
        let held = settings::env_file_value_by_name(self.files.env_path, variable)?;
        Ok(held.filter(|value| !value.is_empty()).or_else(|| {
            text(crate::config::config_json_value_for_path(
                self.files.config,
                key,
            ))
        }))
    }

    fn value(&self, variable: &str, key: &str) -> Result<Option<String>, ToolError> {
        let env = self.env.iter().find(|change| change.name == variable);
        if let Some(value) = env.and_then(|change| change.value.clone()) {
            return Ok(Some(value));
        }
        if let Some(patch) = self.config.iter().find(|patch| patch.path == key) {
            return Ok(json(&patch.value).and_then(text));
        }
        self.old(variable, key)
    }
}

fn text(value: Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(value) => Some(value),
        Value::Array(values) => Some(
            values
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
        ),
        other => Some(other.to_string()),
    }
}

/// The names Labby is to answer to when its address changes: who still uses the
/// old one would be turned away otherwise, the app that made the change first.
fn names_with_old_address(after: &After<'_>) -> Result<Option<String>, ToolError> {
    const KEY: &str = "public_urls.app";
    if !after.changes(PUBLIC_URL, KEY)
        || crate::dispatch::helpers::env_set_outside_dotenv(ALLOWED_HOSTS)
    {
        return Ok(None);
    }
    let host = |address: Option<String>| {
        url::Url::parse(&address?)
            .ok()?
            .host_str()
            .map(str::to_owned)
    };
    let Some(old) = host(after.old(PUBLIC_URL, KEY)?) else {
        return Ok(None);
    };
    let names = after
        .value(ALLOWED_HOSTS, "mcp.allowed_hosts")?
        .unwrap_or_default();
    let known = |name: &str| name.trim().eq_ignore_ascii_case(&old);
    if host(after.value(PUBLIC_URL, KEY)?).is_some_and(|new| known(&new))
        || names.split(',').any(known)
    {
        return Ok(None);
    }
    Ok(Some(if names.trim().is_empty() {
        old
    } else {
        format!("{names},{old}")
    }))
}

#[cfg(test)]
pub(super) fn value_after(
    files: &Files<'_>,
    variable: &str,
    key: &str,
) -> Result<Option<String>, ToolError> {
    let (config, env) = (&[], &[]);
    After { files, config, env }.value(variable, key)
}
