//! Local stdio-proxy preference and bearer-secret setup.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::{ConfigScalarPatch, ConfigScalarValue};
use crate::dispatch::error::ToolError;
use crate::proxy::config::{ProxyAuthMode, ProxyPortPreference, ProxyPreferences};

#[derive(Clone, Deserialize)]
pub struct ProxySetupRequest {
    pub preferences: ProxyPreferences,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub dry_run: bool,
}

impl std::fmt::Debug for ProxySetupRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProxySetupRequest")
            .field("preferences", &self.preferences)
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .field("dry_run", &self.dry_run)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct ProxySetupOutcome {
    pub dry_run: bool,
    pub changed: bool,
    pub config_changed: bool,
    pub secret_changed: bool,
    /// Every setting and file mode that differs, whether written or previewed.
    pub changes: Vec<ProxySetupChange>,
    pub config_path: PathBuf,
    pub env_path: PathBuf,
    pub exposure: crate::proxy::config::ProxyExposure,
    pub auth: ProxyAuthMode,
}

#[derive(Debug, Clone, Serialize, JsonSchema, PartialEq, Eq)]
pub struct ProxySetupChange {
    pub file: PathBuf,
    /// A dotted `config.toml` key, an environment variable, or `mode`.
    pub setting: String,
    /// Absent when the setting is new. A secret reads `<redacted>`.
    pub before: Option<String>,
    pub after: String,
}

/// Add the qualified Microsandbox adapter without replacing other servers or
/// an operator's existing Microsandbox definition. Serialize concurrent writes
/// through the shared host configuration lock and keep the document private.
#[cfg(any(feature = "gateway", test))]
pub(crate) fn configure_microsandbox_at(path: &Path) -> anyhow::Result<()> {
    let lock = crate::config::host_write::HostConfigLock::acquire(path)?;
    let raw = lock.read_raw()?;
    let mut document: serde_json::Value = if raw.trim().is_empty() {
        serde_json::json!({"mcpServers": {}})
    } else {
        serde_json::from_str(&raw)
            .map_err(|_| anyhow::anyhow!("invalid .mcp.json; repair it before sandbox setup"))?
    };
    let servers = document
        .get_mut("mcpServers")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| anyhow::anyhow!(".mcp.json must contain an mcpServers object"))?;
    if servers.contains_key("microsandbox") || servers.values().any(is_microsandbox_entry) {
        return Ok(());
    }
    if servers.len() >= crate::proxy::config::MAX_MCP_SERVERS {
        anyhow::bail!(
            ".mcp.json may contain at most {} MCP servers; remove an entry before sandbox setup",
            crate::proxy::config::MAX_MCP_SERVERS
        );
    }
    servers.insert(
        "microsandbox".into(),
        serde_json::json!({
            "command": "npx", "args": ["-y", "microsandbox-mcp@0.7.6"]
        }),
    );
    lock.write(&serde_json::to_string_pretty(&document)?)?;
    Ok(())
}

#[cfg(any(feature = "gateway", test))]
fn is_microsandbox_entry(entry: &serde_json::Value) -> bool {
    let command = entry.get("command").and_then(serde_json::Value::as_str);
    let direct = command
        .and_then(|command| Path::new(command).file_name())
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|name| {
            matches!(
                name,
                "microsandbox-mcp" | "microsandbox-mcp.exe" | "microsandbox-mcp.cmd"
            )
        });
    direct
        || entry
            .get("args")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|args| {
                args.iter()
                    .filter_map(serde_json::Value::as_str)
                    .any(|argument| {
                        argument == "microsandbox-mcp" || argument.starts_with("microsandbox-mcp@")
                    })
            })
}

#[cfg(test)]
mod sandbox_configuration_tests {
    use super::*;

    #[test]
    fn sandbox_setup_preserves_other_servers_and_custom_runtime() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".mcp.json");
        std::fs::write(
            &path,
            r#"{"mcpServers":{"other":{"command":"other"}},"custom":"retain"}"#,
        )
        .unwrap();
        configure_microsandbox_at(&path).unwrap();
        let first = std::fs::read(&path).unwrap();
        let document: serde_json::Value = serde_json::from_slice(&first).unwrap();
        assert_eq!(document["mcpServers"]["other"]["command"], "other");
        assert_eq!(document["custom"], "retain");
        configure_microsandbox_at(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), first);
        std::fs::write(
            &path,
            r#"{"mcpServers":{"microsandbox":{"command":"custom-runtime"}}}"#,
        )
        .unwrap();
        configure_microsandbox_at(&path).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("custom-runtime")
        );
    }

    #[test]
    fn sandbox_setup_recognizes_custom_names_and_commands() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".mcp.json");
        for entry in [
            serde_json::json!({"command":"npx", "args":["-y", "microsandbox-mcp"]}),
            serde_json::json!({"command":"npx", "args":["-y", "microsandbox-mcp@0.7.6"]}),
            serde_json::json!({"command":"/opt/bin/microsandbox-mcp", "args":["--custom"]}),
        ] {
            let raw = serde_json::to_string(&serde_json::json!({"mcpServers":{"sandbox":entry}}))
                .unwrap();
            std::fs::write(&path, &raw).unwrap();
            configure_microsandbox_at(&path).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        }
    }

    #[test]
    fn sandbox_setup_respects_upstream_capacity_without_changing_full_files() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".mcp.json");
        let mut servers = serde_json::Map::new();
        for index in 0..crate::proxy::config::MAX_MCP_SERVERS - 1 {
            servers.insert(
                format!("server{index}"),
                serde_json::json!({"command":"other"}),
            );
        }
        std::fs::write(
            &path,
            serde_json::to_string(&serde_json::json!({"mcpServers":servers})).unwrap(),
        )
        .unwrap();
        configure_microsandbox_at(&path).unwrap();
        let full = std::fs::read_to_string(&path).unwrap();
        configure_microsandbox_at(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), full);
        servers.insert("last".into(), serde_json::json!({"command":"other"}));
        let raw = serde_json::to_string(&serde_json::json!({"mcpServers":servers})).unwrap();
        std::fs::write(&path, &raw).unwrap();
        assert!(
            configure_microsandbox_at(&path)
                .unwrap_err()
                .to_string()
                .contains("at most 16")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        servers.insert(
            "last".into(),
            serde_json::json!({"command":"npx","args":["microsandbox-mcp"]}),
        );
        let raw = serde_json::to_string(&serde_json::json!({"mcpServers":servers})).unwrap();
        std::fs::write(&path, &raw).unwrap();
        configure_microsandbox_at(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    }

    #[test]
    fn malformed_configuration_is_never_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".mcp.json");
        for raw in ["invalid", "{}", r#"{"mcpServers":[]}"#] {
            std::fs::write(&path, raw).unwrap();
            assert!(configure_microsandbox_at(&path).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        }
    }

    #[cfg(unix)]
    #[test]
    fn linked_configuration_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".mcp.json");
        let target = temp.path().join("unrelated");
        std::fs::write(&target, "retain").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(configure_microsandbox_at(&path).is_err());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "retain");
    }
}

pub fn configure(request: ProxySetupRequest) -> Result<ProxySetupOutcome, ToolError> {
    let home = super::client::lab_home();
    configure_at(&home.join("config.toml"), &home.join(".env"), request)
}

pub fn configure_at(
    config_path: &Path,
    env_path: &Path,
    request: ProxySetupRequest,
) -> Result<ProxySetupOutcome, ToolError> {
    request
        .preferences
        .validate()
        .map_err(|error| invalid_proxy_config(error.to_string()))?;
    if request
        .bearer_token
        .as_deref()
        .is_some_and(|token| token.trim().is_empty())
    {
        return Err(invalid_proxy_config(
            "bearer token supplied on stdin must not be empty".to_string(),
        ));
    }

    if request.dry_run {
        return preview_at(config_path, env_path, request);
    }

    apply_at(config_path, env_path, request)
}

fn preview_at(
    config_path: &Path,
    env_path: &Path,
    mut request: ProxySetupRequest,
) -> Result<ProxySetupOutcome, ToolError> {
    let temp = private_tempdir().map_err(io_error)?;
    let temp_config = temp.path().join("config.toml");
    let temp_env = temp.path().join(".env");
    copy_if_present(config_path, &temp_config)?;
    copy_if_present(env_path, &temp_env)?;
    request.dry_run = false;
    let mut outcome = apply_at(&temp_config, &temp_env, request)?;
    outcome.dry_run = true;
    for change in &mut outcome.changes {
        change.file = if change.file == temp_env {
            env_path.to_path_buf()
        } else {
            config_path.to_path_buf()
        };
    }
    // The copies are in a private directory, the real files may not be.
    if let Some(change) = mode_change(secret_parent(env_path), PRIVATE_DIRECTORY)? {
        outcome.changes.push(change);
        outcome.secret_changed = true;
        outcome.changed = true;
    }
    outcome.config_path = config_path.to_path_buf();
    outcome.env_path = env_path.to_path_buf();
    Ok(outcome)
}

/// For copies of the secret file. The default mode lets other users in.
fn private_tempdir() -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(PRIVATE_DIRECTORY));
    }
    builder.tempdir()
}

fn apply_at(
    config_path: &Path,
    env_path: &Path,
    request: ProxySetupRequest,
) -> Result<ProxySetupOutcome, ToolError> {
    let before_config = read_optional(config_path)?;
    let before_env = read_optional(env_path)?;
    let mut secret_changes = Vec::from_iter(ensure_secret_parent_permissions(env_path)?);

    if request.preferences.auth == ProxyAuthMode::Bearer {
        let key = request.preferences.bearer_token_env.clone();
        let existing = env_value(env_path, &key)?;
        let token = request
            .bearer_token
            .or_else(|| existing.clone())
            .unwrap_or_else(super::token::generate_mcp_token);
        if existing.as_ref() != Some(&token) {
            secret_changes.push(ProxySetupChange {
                file: env_path.to_path_buf(),
                setting: key.clone(),
                before: existing.map(|_| REDACTED.to_string()),
                after: REDACTED.to_string(),
            });
        }
        // The merge itself can already give the file its private mode.
        secret_changes.extend(mode_change(env_path, PRIVATE_FILE)?);
        crate::config::env_merge::merge(
            env_path,
            crate::config::env_merge::MergeRequest {
                entries: vec![crate::config::env_merge::EnvEntry::new(key, token)],
                force: true,
                expected_mtime: None,
            },
        )
        .map_err(|error| ToolError::Sdk {
            sdk_kind: error.kind().to_string(),
            message: "failed to store proxy bearer secret".to_string(),
        })?;
        ensure_mode(env_path, PRIVATE_FILE)?;
    }

    // Saving the file gives it its private mode.
    let config_mode = mode_change(config_path, PRIVATE_FILE)?;
    crate::config::patch_config_scalars(config_path, &preference_patches(&request.preferences))
        .map_err(|error| {
            invalid_proxy_config(format!("failed to persist proxy config: {error:#}"))
        })?;

    let after_config = read_optional(config_path)?;
    let config_changed = before_config != after_config;
    let secret_changed = before_env != read_optional(env_path)? || !secret_changes.is_empty();
    let mut changes = config_changes(
        config_path,
        before_config.as_deref(),
        after_config.as_deref(),
    );
    if config_changed {
        changes.extend(config_mode);
    }
    changes.extend(secret_changes);
    Ok(ProxySetupOutcome {
        dry_run: false,
        changed: config_changed || secret_changed,
        config_changed,
        secret_changed,
        changes,
        config_path: config_path.to_path_buf(),
        env_path: env_path.to_path_buf(),
        exposure: request.preferences.exposure,
        auth: request.preferences.auth,
    })
}

const REDACTED: &str = "<redacted>";
const PRIVATE_DIRECTORY: u32 = 0o700;
const PRIVATE_FILE: u32 = 0o600;

/// The settings that differ between two versions of `config.toml`.
fn config_changes(
    path: &Path,
    before: Option<&[u8]>,
    after: Option<&[u8]>,
) -> Vec<ProxySetupChange> {
    let settings = |bytes: Option<&[u8]>| {
        let table = bytes
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(|raw| raw.parse::<toml::Table>().ok())
            .unwrap_or_default();
        let mut settings = BTreeMap::new();
        flatten("", table, &mut settings);
        settings
    };
    let before = settings(before);
    settings(after)
        .into_iter()
        .filter(|(key, value)| before.get(key) != Some(value))
        .map(|(key, value)| ProxySetupChange {
            file: path.to_path_buf(),
            before: before.get(&key).cloned(),
            setting: key,
            after: value,
        })
        .collect()
}

fn flatten(prefix: &str, table: toml::Table, settings: &mut BTreeMap<String, String>) {
    for (key, value) in table {
        let key = if prefix.is_empty() {
            key
        } else {
            format!("{prefix}.{key}")
        };
        match value {
            toml::Value::Table(table) => flatten(&key, table, settings),
            value => drop(settings.insert(key, value.to_string())),
        }
    }
}

fn secret_parent(path: &Path) -> &Path {
    path.parent().unwrap_or_else(|| Path::new("."))
}

fn ensure_secret_parent_permissions(path: &Path) -> Result<Option<ProxySetupChange>, ToolError> {
    let parent = secret_parent(path);
    let existed = parent.is_dir();
    std::fs::create_dir_all(parent).map_err(io_error)?;
    // The mode of a folder that this creates is no change to report.
    Ok(ensure_mode(parent, PRIVATE_DIRECTORY)?.filter(|_| existed))
}

fn ensure_mode(path: &Path, mode: u32) -> Result<Option<ProxySetupChange>, ToolError> {
    let change = mode_change(path, mode)?;
    #[cfg(unix)]
    if change.is_some() {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(io_error)?;
    }
    Ok(change)
}

/// What giving `path` this mode would change; nothing for a missing path.
#[cfg(unix)]
fn mode_change(path: &Path, mode: u32) -> Result<Option<ProxySetupChange>, ToolError> {
    use std::os::unix::fs::PermissionsExt as _;

    let current = match std::fs::metadata(path) {
        Ok(metadata) => metadata.permissions().mode() & 0o777,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error(error)),
    };
    Ok((current != mode).then(|| ProxySetupChange {
        file: path.to_path_buf(),
        setting: "mode".to_string(),
        before: Some(format!("{current:04o}")),
        after: format!("{mode:04o}"),
    }))
}

#[cfg(not(unix))]
fn mode_change(_path: &Path, _mode: u32) -> Result<Option<ProxySetupChange>, ToolError> {
    Ok(None)
}

fn preference_patches(preferences: &ProxyPreferences) -> Vec<ConfigScalarPatch> {
    let exposure = match preferences.exposure {
        crate::proxy::config::ProxyExposure::Tailscale => "tailscale",
        crate::proxy::config::ProxyExposure::Funnel => "funnel",
        crate::proxy::config::ProxyExposure::Local => "local",
    };
    let auth = match preferences.auth {
        ProxyAuthMode::Tailnet => "tailnet",
        ProxyAuthMode::Bearer => "bearer",
        ProxyAuthMode::Oauth => "oauth",
        ProxyAuthMode::None => "none",
    };
    let port = match preferences.port {
        ProxyPortPreference::Fixed(port) => ConfigScalarValue::I64(i64::from(port)),
        ProxyPortPreference::Mode(_) => ConfigScalarValue::String("random".to_string()),
    };
    vec![
        ConfigScalarPatch::new("proxy.exposure", ConfigScalarValue::String(exposure.into())),
        ConfigScalarPatch::new("proxy.auth", ConfigScalarValue::String(auth.into())),
        ConfigScalarPatch::new(
            "proxy.path",
            ConfigScalarValue::String(preferences.path.clone()),
        ),
        ConfigScalarPatch::new("proxy.port", port),
        ConfigScalarPatch::new(
            "proxy.port_range_start",
            ConfigScalarValue::I64(i64::from(preferences.port_range_start)),
        ),
        ConfigScalarPatch::new(
            "proxy.port_range_end",
            ConfigScalarValue::I64(i64::from(preferences.port_range_end)),
        ),
        ConfigScalarPatch::new(
            "proxy.bearer_token_env",
            ConfigScalarValue::String(preferences.bearer_token_env.clone()),
        ),
        ConfigScalarPatch::new(
            "proxy.oauth_scopes",
            ConfigScalarValue::StringList(preferences.oauth_scopes.clone()),
        ),
        ConfigScalarPatch::new(
            "proxy.inherit_env",
            ConfigScalarValue::StringList(preferences.inherit_env.clone()),
        ),
        ConfigScalarPatch::new(
            "proxy.shutdown_grace_ms",
            ConfigScalarValue::I64(preferences.shutdown_grace_ms as i64),
        ),
    ]
}

fn env_value(path: &Path, key: &str) -> Result<Option<String>, ToolError> {
    if !path.exists() {
        return Ok(None);
    }
    let iter = dotenvy::from_path_iter(path).map_err(|error| ToolError::Sdk {
        sdk_kind: "invalid_config".to_string(),
        message: format!(
            "failed to parse proxy secret file: {}",
            labby_runtime::dotenv::describe_file_error(path, &error)
        ),
    })?;
    for item in iter {
        let (candidate, value) = item.map_err(|error| ToolError::Sdk {
            sdk_kind: "invalid_config".to_string(),
            message: format!(
                "failed to parse proxy secret file: {}",
                labby_runtime::dotenv::describe_file_error(path, &error)
            ),
        })?;
        if candidate == key && !value.is_empty() {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, ToolError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(error)),
    }
}

fn copy_if_present(source: &Path, destination: &Path) -> Result<(), ToolError> {
    if source.exists() {
        std::fs::copy(source, destination).map_err(io_error)?;
    }
    Ok(())
}

fn io_error(error: std::io::Error) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: error.to_string(),
    }
}

fn invalid_proxy_config(message: String) -> ToolError {
    ToolError::InvalidParam {
        message,
        param: "proxy".to_string(),
    }
}

#[cfg(test)]
#[path = "proxy_tests.rs"]
mod tests;
