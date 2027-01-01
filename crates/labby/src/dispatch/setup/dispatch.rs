//! Action router for the `setup` Bootstrap orchestrator.
//!
//! Dispatch event field policy: the actions in [`REDACTED_LOG_ACTIONS`]
//! log without their `params` field — drafts may carry secret values
//! en route to disk and must never be visible in logs. Dispatch sees
//! the trimmed action name (e.g. `"draft.set"`, not `"setup.draft.set"`),
//! so the allowlist matches on the trimmed form.
//!
//! `setup.draft.commit` invokes `doctor::dispatch("audit.full", _)`
//! synchronously (buffered) — the orchestrator must make an atomic
//! gate decision over the full audit, so streaming is reserved for a
//! future `setup.audit.preview` action that wraps `stream_audit_full`.

use crate::dispatch::doctor::{Report, Severity};
use crate::dispatch::setup::{CommitOutcome, DraftEntry, SetupClient};
use labby_primitives::action::ActionSpec;
use labby_primitives::plugin::PluginMeta;
use serde::Deserialize as _;
use serde_json::{Value, json};

use std::time::Duration;

use crate::config::env_merge::{self, EnvEntry, MergeRequest, snapshot_mtime};
use crate::config::{config_toml_path, patch_built_in_upstream_apis_enabled};
#[cfg(feature = "gateway")]
use crate::dispatch::gateway::current_gateway_manager;

/// Maximum elapsed time for the inline doctor.audit.full call inside
/// setup.draft.commit. A misconfigured probe (network hang, dead host)
/// will return audit_timeout instead of stalling the wizard forever.
const AUDIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Actions whose `params` field is dropped from dispatch event logs to
/// prevent secret-bearing draft values from leaking into log sinks.
/// Keep this in sync with the catalog — every action that accepts a
/// `value` parameter or commits the draft must be listed here.
const REDACTED_LOG_ACTIONS: &[&str] = &[
    "draft.set",
    "draft.commit",
    "finalize",
    "mcp.verification.call",
    "settings.update",
    "settings.env.update",
    "settings.config.update",
    "proxy.configure",
];
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{action_schema, help_payload, to_json};
use crate::registry::{
    RegisteredService, RegisteredServiceKind, bootstrap_operator_services,
    built_in_upstream_api_services, service_meta,
};

use super::caller::SetupCaller;
use super::catalog::ACTIONS;
use super::client::{cached_env_var_index, cached_registry, draft_path, env_path};
use super::draft;
use super::params::{parse_entries, parse_force, parse_services_filter};
use super::secret_mask;
use super::state;

/// Top-level action dispatch for callers that report no operator evidence.
///
/// Fails closed: the caller is [`SetupCaller::Delegated`], so authentication
/// environment keys cannot be staged or committed through this entry point.
/// Surfaces that can prove operator authority use [`dispatch_for_caller`].
pub async fn dispatch(action: &str, params: Value) -> Result<Value, ToolError> {
    dispatch_for_caller(SetupCaller::Delegated, action, params).await
}

/// Top-level action dispatch with the caller authority classified by
/// [`SetupCaller::classify`].
pub async fn dispatch_for_caller(
    caller: SetupCaller,
    action: &str,
    params: Value,
) -> Result<Value, ToolError> {
    let start = std::time::Instant::now();
    let result = dispatch_inner(caller, action, &params).await;
    let elapsed_ms = start.elapsed().as_millis();
    let log_params = !REDACTED_LOG_ACTIONS.contains(&action);
    log_outcome(action, log_params, &params, elapsed_ms, &result);
    result
}

async fn dispatch_inner(
    caller: SetupCaller,
    action: &str,
    params: &Value,
) -> Result<Value, ToolError> {
    match action {
        "help" => Ok(help_payload("setup", ACTIONS)),
        "mcp.verification.tools"
        | "mcp.verification.call"
        | "clients.session.start"
        | "clients.session.revoke" => Err(ToolError::Forbidden {
            message: "MCP verification requires an authenticated gateway caller context".into(),
            required_scopes: vec![],
        }),
        "schema" => {
            let a = crate::dispatch::helpers::require_str(params, "action")?;
            action_schema(ACTIONS, a)
        }
        "state" => run_blocking_setup("state", state_action).await,
        "readiness.state" | "readiness.clients.defer" => {
            blocking_params("readiness.state", params, super::readiness::state_action).await
        }
        "bootstrap" => run_blocking_setup("bootstrap", super::bootstrap_action).await,
        "schema.get" => {
            let params = params.clone();
            run_blocking_setup("schema.get", move || schema_get_action(&params)).await
        }
        "draft.get" => run_blocking_setup("draft.get", draft_get_action).await,
        "draft.set" => {
            let params = params.clone();
            run_blocking_setup("draft.set", move || draft_set_action(caller, &params)).await
        }
        "draft.discard" => run_blocking_setup("draft.discard", draft_discard_action).await,
        "draft.commit" => draft_commit_action(caller, params).await,
        "settings.schema" => {
            let mut schema = super::settings::schema_response();
            super::settings::in_dotenv::mark_restarts(&env_path(), &mut schema.fields)?;
            to_json(schema)
        }
        "settings.state" => blocking_params("settings.state", params, settings_state_action).await,
        "settings.update" => {
            blocking_params("settings.update", params, settings_update_action).await
        }
        "settings.env.update" => {
            let params = params.clone();
            run_blocking_setup("settings.env.update", move || {
                settings_env_update_action(caller, &params)
            })
            .await
        }
        "settings.config.update" => {
            #[cfg(feature = "gateway")]
            {
                let entries = parse_update_entries(params)?;
                let keys: Vec<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
                crate::config::followed::may_change(&keys)?;
            }
            let params = params.clone();
            run_blocking_setup("settings.config.update", move || {
                settings_config_update_action(caller, &params)
            })
            .await
        }
        "settings.advanced_state" => {
            blocking_params(
                "settings.advanced_state",
                params,
                settings_advanced_state_action,
            )
            .await
        }
        "settings.env_schema" => settings_env_schema_action(),
        "settings.restart.state" => {
            run_blocking_setup("settings.restart.state", || {
                to_json(super::settings_restart::state()?)
            })
            .await
        }
        "settings.restart" => {
            let now = params.get("now").and_then(Value::as_bool).unwrap_or(false);
            run_blocking_setup("settings.restart", move || {
                to_json(super::settings_restart::restart(now)?)
            })
            .await
        }
        "settings.restart.confirm" => {
            let id = crate::dispatch::helpers::require_str(params, "id")?.to_owned();
            run_blocking_setup("settings.restart.confirm", move || {
                to_json(super::settings_restart::confirm(&id)?)
            })
            .await
        }
        "check" => run_blocking_setup("check", setup_check_action).await,
        "repair" => run_blocking_setup("repair", setup_repair_action).await,
        "proxy.configure" => {
            let request = serde_json::from_value::<super::proxy::ProxySetupRequest>(params.clone())
                .map_err(|error| ToolError::InvalidParam {
                    message: format!("invalid proxy setup request: {error}"),
                    param: "preferences".to_string(),
                })?;
            run_blocking_setup("proxy.configure", move || {
                to_json(super::proxy::configure(request)?)
            })
            .await
        }
        "finalize" => draft_commit_action(caller, params).await,
        unknown => Err(ToolError::UnknownAction {
            message: format!("unknown action `{unknown}` for service `setup`"),
            valid: ACTIONS.iter().map(|s| s.name.to_string()).collect(),
            hint: None,
        }),
    }
}

async fn run_blocking_setup<T, F>(operation: &'static str, task: F) -> Result<T, ToolError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ToolError> + Send + 'static,
{
    #[cfg(test)]
    let task = {
        let home = crate::dispatch::helpers::test_lab_home();
        move || {
            let _home_guard = home.map(crate::dispatch::helpers::TestLabHomeGuard::set);
            task()
        }
    };
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|error| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("setup {operation} worker failed: {error}"),
        })?
}

async fn blocking_params(
    operation: &'static str,
    params: &Value,
    task: fn(&Value) -> Result<Value, ToolError>,
) -> Result<Value, ToolError> {
    let params = params.clone();
    run_blocking_setup(operation, move || task(&params)).await
}

fn setup_check_action() -> Result<Value, ToolError> {
    to_json(super::local_setup::run(super::local_setup::Mode::Check)?)
}

fn setup_repair_action() -> Result<Value, ToolError> {
    to_json(super::local_setup::run(super::local_setup::Mode::Repair)?)
}

fn state_action() -> Result<Value, ToolError> {
    to_json(state::snapshot(cached_registry())?)
}

fn schema_get_action(params: &Value) -> Result<Value, ToolError> {
    let registry = cached_registry();
    let filter = parse_services_filter(params);
    let mut services_out = serde_json::Map::new();
    for entry in registry.services() {
        if let Some(ref allowed) = filter
            && !allowed.iter().any(|s| s == entry.name)
        {
            continue;
        }
        let Some(meta) = service_meta(entry.name) else {
            continue;
        };
        services_out.insert(entry.name.to_string(), service_schema(entry, meta));
    }
    Ok(json!({ "services": Value::Object(services_out) }))
}

fn service_schema(entry: &RegisteredService, meta: &PluginMeta) -> Value {
    let env_var_to_schema = |is_required: bool, var: &labby_primitives::plugin::EnvVar| -> Value {
        let mut entry = serde_json::Map::new();
        entry.insert("name".into(), json!(var.name));
        entry.insert("description".into(), json!(var.description));
        entry.insert("example".into(), json!(var.example));
        entry.insert("secret".into(), json!(var.secret));
        entry.insert("required".into(), json!(is_required));
        if let Some(ui) = var.ui {
            entry.insert("ui".into(), ui_schema_to_json(ui));
        }
        Value::Object(entry)
    };
    let mut env_array: Vec<Value> = meta
        .required_env
        .iter()
        .map(|v| env_var_to_schema(true, v))
        .collect();
    env_array.extend(
        meta.optional_env
            .iter()
            .map(|v| env_var_to_schema(false, v)),
    );
    json!({
        "name": meta.name,
        "display_name": meta.display_name,
        "description": meta.description,
        "category": format!("{:?}", meta.category).to_lowercase(),
        "supports_multi_instance": meta.supports_multi_instance,
        "default_port": meta.default_port,
        "built_in_upstream_api": entry.kind == RegisteredServiceKind::BuiltInUpstreamApi,
        "env": env_array,
    })
}

fn settings_state_action(params: &Value) -> Result<Value, ToolError> {
    let section = requested_section(params)?;
    let path = config_toml_path().map_err(|error| ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!("cannot resolve config.toml path: {error}"),
    })?;
    let cfg = load_settings_config(&path)?;
    to_json(super::settings::state_response(
        &cfg,
        path.display().to_string(),
        env_path().display().to_string(),
        &section,
    )?)
}

fn settings_advanced_state_action(params: &Value) -> Result<Value, ToolError> {
    let mut params = params.clone();
    if let Some(map) = params.as_object_mut() {
        map.insert("section".into(), Value::String("advanced".into()));
    } else {
        params = json!({ "section": "advanced" });
    }
    settings_state_action(&params)
}

fn requested_section(params: &Value) -> Result<String, ToolError> {
    Ok(params
        .get("section")
        .and_then(Value::as_str)
        .unwrap_or("core")
        .to_string())
}

fn parse_update_entries(
    params: &Value,
) -> Result<Vec<super::settings::SettingsUpdateEntry>, ToolError> {
    serde_json::from_value(params.get("entries").cloned().unwrap_or(Value::Null)).map_err(|_| {
        ToolError::InvalidParam {
            message: "entries must be an array of settings updates".into(),
            param: "entries".into(),
        }
    })
}

fn settings_env_update_action(caller: SetupCaller, params: &Value) -> Result<Value, ToolError> {
    let entries = parse_update_entries(params)?;
    // Authentication keys (for example the administrator list) are reserved
    // for the operator on this path exactly as on draft.set/draft.commit.
    caller.ensure_may_write(entries.iter().map(|entry| entry.key.as_str()))?;
    let env_entries = super::settings::env_entries_from_updates(&entries)?;
    let env = env_path();
    let _changing = one_change_at_a_time();
    let seen = snapshot_mtime(&env);
    super::settings::validate_env_previous(&entries, &env)?;
    let param = entries.first().map_or("entries", |entry| &entry.key);
    ensure_env_still_starts(&env, &env_entries, param)?;
    let mut changes = env_entries
        .into_iter()
        .map(|entry| super::settings::in_dotenv::Change {
            name: entry.key,
            value: Some(entry.value),
        })
        .collect();
    let path = config_toml_path().map_err(config_path_error)?;
    write_settings(&path, (&env, seen), &[], &[], &mut changes)?;
    tracing::info!(
        surface = "dispatch",
        service = "setup",
        action = "settings.env.update.success",
        written = changes.len(),
        "settings env update success"
    );
    settings_state_action(params)
}

/// Refuse `.env` values with which the next start would refuse the sign-in.
fn ensure_env_still_starts(
    env: &std::path::Path,
    entries: &[DraftEntry],
    param: &str,
) -> Result<(), ToolError> {
    let config = config_toml_path()
        .ok()
        .and_then(|path| load_settings_config(&path).ok())
        .unwrap_or_default();
    super::settings::ensure_sign_in_still_starts((&config, &config), env, entries).map_err(
        |error| ToolError::InvalidParam {
            message: format!("{error:#}"),
            param: param.to_owned(),
        },
    )
}

fn settings_config_update_action(caller: SetupCaller, params: &Value) -> Result<Value, ToolError> {
    use super::settings::in_dotenv;

    let entries = parse_update_entries(params)?;
    // Checks every entry, whichever file it goes to.
    super::settings::config_patches_from_entries(&entries)?;
    let path = config_toml_path().map_err(|error| ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!("cannot resolve config.toml path: {error}"),
    })?;
    let env = env_path();
    let _changing = one_change_at_a_time();
    let seen = snapshot_mtime(&env);
    let current = load_settings_config(&path)?;
    let (entries, mut in_env) = in_dotenv::split(caller, &current, &env, entries)?;
    let patches = super::settings::config_patches_from_entries(&entries)?;
    let expected = super::settings::expected_config_scalars(&entries)?;
    let outcome = write_settings(&path, (&env, seen), &patches, &expected, &mut in_env)?;
    to_json(super::settings::SettingsMutationOutcome {
        state: super::settings::state_response(
            &outcome.config,
            path.display().to_string(),
            env.display().to_string(),
            requested_section(params)?.as_str(),
        )?,
        backup_path: outcome.backup_path.map(|path| path.display().to_string()),
        maintenance_warning: outcome.maintenance_warning,
    })
}

fn config_path_error(error: anyhow::Error) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!("cannot resolve config.toml path: {error}"),
    }
}

/// Held from the look at the old values until the new ones are written.
fn one_change_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static CHANGING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    CHANGING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Write checked changes to both files, and remember what they replace until
/// Labby has restarted with them. `seen` is when `.env` had last changed before
/// its old values were checked.
fn write_settings(
    config_path: &std::path::Path,
    (env, seen): (&std::path::Path, Option<std::time::SystemTime>),
    patches: &[crate::config::ConfigScalarPatch],
    expected: &[crate::config::ExpectedConfigScalar],
    in_env: &mut Vec<super::settings::in_dotenv::Change>,
) -> Result<crate::config::ConfigPatchOutcome, ToolError> {
    use super::settings_restart::{Files, before_write, lock};

    let root = env.parent().unwrap_or(std::path::Path::new("."));
    let _lock = lock(root).map_err(|error| ToolError::Conflict {
        message: format!("{error:#}"),
        existing_id: "settings.restart".into(),
    })?;
    // Before config.toml is written, too: both change, or neither.
    if !in_env.is_empty() && snapshot_mtime(env) != seen {
        return Err(map_merge_err(env_merge::MergeError::WriteConflict {
            path: env.to_path_buf(),
            reason: env_merge::WriteConflictReason::MtimeSkew,
        }));
    }
    let files = Files {
        config: &load_settings_config(config_path)?,
        config_path,
        env_path: env,
    };
    let on_disk =
        || [config_path, env].map(|path| std::fs::read_to_string(path).unwrap_or_default());
    let before = on_disk();
    let remembered = before_write(&files, patches, in_env)?;
    let accept = |old: &_, new: &_| {
        super::settings::ensure_sign_in_still_starts_after((old, new), env, in_env)
    };
    let written =
        crate::config::patch_config_scalars_accepted(config_path, patches, expected, &accept)
            .map_err(config_io_error)
            .and_then(|outcome| {
                match super::settings::in_dotenv::write(env, in_env, seen) {
                    Ok(()) => Ok(outcome),
                    Err(failed) => {
                        // A refused save leaves neither half behind.
                        if !failed.wrote
                            && let Some((before, ours)) = &outcome.replaced
                        {
                            put_config_back(config_path, ours, before);
                        }
                        Err(failed.error)
                    }
                }
            });
    // An error can also come after a file was replaced, and then there is
    // something to take back.
    if written.is_err() && on_disk() == before {
        remembered.forget(root);
    }
    written
}

/// Write `before` over `ours`, unless somebody has changed the file since. If
/// that fails, the change stays remembered and a restart can take it back.
fn put_config_back(path: &std::path::Path, ours: &str, before: &str) {
    let put_back = crate::config::host_write::HostConfigLock::acquire(path).and_then(|lock| {
        if lock.read_raw()? == ours {
            lock.write(before)?;
        }
        Ok(())
    });
    if let Err(error) = put_back {
        tracing::warn!(
            surface = "dispatch",
            service = "setup",
            action = "settings.config.put_back",
            kind = "write_failed",
            error = %error,
            "config.toml keeps a change whose other half was not saved"
        );
    }
}

fn settings_env_schema_action() -> Result<Value, ToolError> {
    to_json(super::settings::env_schema()?)
}

fn settings_update_action(params: &Value) -> Result<Value, ToolError> {
    let path = config_toml_path().map_err(|error| ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!("cannot resolve config.toml path: {error}"),
    })?;
    let enabled = parse_built_in_upstream_apis_enabled(params)?;
    let current = load_settings_config(&path)?;
    let previous_enabled = current.services.built_in_upstream_apis_enabled;
    let changed = previous_enabled != enabled;
    let cfg = if changed {
        patch_built_in_upstream_apis_enabled(&path, enabled).map_err(config_io_error)?
    } else {
        current
    };
    if changed {
        refresh_built_in_upstream_registry(enabled);
    }
    let restart_required = false;
    Ok(settings_state_json(
        &cfg,
        path.display().to_string(),
        restart_required,
        changed,
        Some(previous_enabled),
    ))
}

pub(crate) fn refresh_built_in_upstream_registry(enabled: bool) {
    crate::registry::set_runtime_built_in_upstream_apis_enabled(enabled);
    // Replace the registry used by subsequent upstream discovery.
    // The gateway manager only exists with the gateway feature; without it there
    // is nothing to refresh.
    #[cfg(feature = "gateway")]
    if let Some(manager) = current_gateway_manager() {
        let registry: std::sync::Arc<
            dyn labby_gateway::gateway::service_registry::GatewayServiceRegistry,
        > = std::sync::Arc::new(crate::registry::filter_built_in_upstream_apis(
            crate::registry::build_default_registry(),
            enabled,
        ));
        manager.set_builtin_service_registry(registry);
    }
}

fn load_settings_config(path: &std::path::Path) -> Result<crate::config::LabConfig, ToolError> {
    crate::config::load_toml(&[path.to_path_buf()]).map_err(config_io_error)
}

fn config_io_error(error: anyhow::Error) -> ToolError {
    // A typed failure, such as a busy gateway configuration, keeps its kind.
    let error = match error.downcast::<ToolError>() {
        Ok(error) => return error,
        Err(error) => error,
    };
    let detail = format!("{error:#}");
    let param = stale_setting_param(&detail)
        .unwrap_or("config.toml")
        .to_string();
    ToolError::InvalidParam {
        message: format!("invalid settings config: {detail}"),
        param,
    }
}

fn stale_setting_param(message: &str) -> Option<&str> {
    const PREFIX: &str = "setting `";
    const SUFFIX: &str = "` changed since it was loaded";
    let start = message.find(PREFIX)? + PREFIX.len();
    let rest = &message[start..];
    let end = rest.find(SUFFIX)?;
    Some(&rest[..end])
}

fn parse_built_in_upstream_apis_enabled(params: &Value) -> Result<bool, ToolError> {
    let flat_key = "services.built_in_upstream_apis_enabled";
    let object = params.as_object().ok_or_else(|| ToolError::InvalidParam {
        message: "settings.update requires an object patch".into(),
        param: "params".into(),
    })?;

    for key in object.keys() {
        if key != flat_key && key != "services" && key != "confirm" {
            return Err(ToolError::InvalidParam {
                message: format!("unknown settings.update parameter `{key}`"),
                param: key.clone(),
            });
        }
    }

    let mut parsed = parse_optional_bool(params.get(flat_key), flat_key)?;
    if let Some(services) = params.get("services") {
        let services = services
            .as_object()
            .ok_or_else(|| ToolError::InvalidParam {
                message: "services must be an object".into(),
                param: "services".into(),
            })?;
        for key in services.keys() {
            if key != "built_in_upstream_apis_enabled" {
                return Err(ToolError::InvalidParam {
                    message: format!("unknown settings.update services parameter `{key}`"),
                    param: format!("services.{key}"),
                });
            }
        }
        if let Some(value) = services.get("built_in_upstream_apis_enabled") {
            let nested = parse_required_bool(value, "services.built_in_upstream_apis_enabled")?;
            if let Some(flat) = parsed
                && flat != nested
            {
                return Err(ToolError::InvalidParam {
                    message: "conflicting values for services.built_in_upstream_apis_enabled"
                        .into(),
                    param: flat_key.into(),
                });
            }
            parsed = Some(nested);
        }
    }

    parsed.ok_or_else(|| ToolError::InvalidParam {
        message: "settings.update requires services.built_in_upstream_apis_enabled".into(),
        param: flat_key.into(),
    })
}

fn parse_optional_bool(
    value: Option<&Value>,
    param: &'static str,
) -> Result<Option<bool>, ToolError> {
    value
        .map(|value| parse_required_bool(value, param))
        .transpose()
}

fn parse_required_bool(value: &Value, param: &'static str) -> Result<bool, ToolError> {
    value.as_bool().ok_or_else(|| ToolError::InvalidParam {
        message: format!("{param} must be a boolean"),
        param: param.into(),
    })
}

fn settings_state_json(
    cfg: &crate::config::LabConfig,
    config_path: String,
    restart_required: bool,
    changed: bool,
    previous_built_in_upstream_apis_enabled: Option<bool>,
) -> Value {
    let registry = cached_registry();
    json!({
        "config_path": config_path,
        "changed": changed,
        "previous": {
            "services": {
                "built_in_upstream_apis_enabled": previous_built_in_upstream_apis_enabled,
            },
        },
        "restart_required": restart_required,
        "restart_note": "Changes to built-in upstream API services apply to gateway discovery immediately. Restart labby serve only if you need HTTP route mounting to match the new policy.",
        "services": {
            "built_in_upstream_apis_enabled": cfg.services.built_in_upstream_apis_enabled,
            "built_in_upstream_api_services": built_in_upstream_api_services(registry),
            "bootstrap_services": bootstrap_operator_services(registry),
        },
        "surfaces": settings_surfaces_json(cfg),
    })
}

fn settings_surfaces_json(cfg: &crate::config::LabConfig) -> Value {
    let mcp_transport = std::env::var("LABBY_MCP_TRANSPORT")
        .ok()
        .or_else(|| cfg.mcp.transport.clone())
        .unwrap_or_else(|| "http".into());
    let mcp_host = std::env::var("LABBY_MCP_HTTP_HOST")
        .ok()
        .or_else(|| cfg.mcp.host.clone())
        .unwrap_or_else(|| "127.0.0.1".into());
    let mcp_port = std::env::var("LABBY_MCP_HTTP_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .or(cfg.mcp.port)
        .unwrap_or(8765);
    let web_auth_disabled = std::env::var(crate::config::WEB_UI_AUTH_DISABLED_ENV)
        .ok()
        .or_else(|| std::env::var(crate::config::WEB_UI_AUTH_DISABLED_LEGACY_ENV).ok())
        .and_then(|value| match value.as_str() {
            "1" | "true" | "TRUE" | "yes" | "YES" => Some(true),
            "0" | "false" | "FALSE" | "no" | "NO" => Some(false),
            _ => None,
        })
        .or(cfg.web.disable_auth)
        .unwrap_or(false);
    let auth_mode = std::env::var("LABBY_AUTH_MODE")
        .ok()
        .or_else(|| cfg.auth.as_ref().and_then(|auth| auth.mode.clone()))
        .unwrap_or_else(|| "bearer".into());
    let public_url = std::env::var("LABBY_PUBLIC_URL")
        .ok()
        .or_else(|| cfg.auth.as_ref().and_then(|auth| auth.public_url.clone()));

    json!({
        "mcp": {
            "transport": mcp_transport,
            "host": mcp_host,
            "port": mcp_port,
            "protocol_version": "2026-07-28",
            "lifecycle": "stateless",
        },
        "web": {
            "auth_disabled": web_auth_disabled,
            "assets_dir": cfg.web.assets_dir.as_ref().map(|path| path.display().to_string()),
        },
        "auth": {
            "mode": auth_mode,
            "public_url": public_url,
        },
    })
}

fn ui_schema_to_json(ui: &labby_primitives::plugin_ui::UiSchema) -> Value {
    use labby_primitives::plugin_ui::FieldKind;
    let kind_str = match ui.kind {
        FieldKind::Text => "text",
        FieldKind::Secret => "secret",
        FieldKind::Url => "url",
        FieldKind::Bool => "bool",
        FieldKind::Number => "number",
        FieldKind::FilePath => "file_path",
        FieldKind::Enum { .. } => "enum",
    };
    let enum_values: Option<Vec<&str>> = match ui.kind {
        FieldKind::Enum { values } => Some(values.to_vec()),
        _ => None,
    };
    json!({
        "kind": kind_str,
        "enum_values": enum_values,
        "advanced": ui.advanced,
        "help_url": ui.help_url,
        "depends_on": ui.depends_on,
        "validation": {
            "required": ui.validation.required,
            "min_length": ui.validation.min_length,
            "max_length": ui.validation.max_length,
            "pattern": ui.validation.pattern,
        },
    })
}

fn draft_get_action() -> Result<Value, ToolError> {
    let path = draft_path();
    let entries = match draft::read_entries(&path) {
        Ok(entries) => entries,
        Err(draft::DraftReadError::Read { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Vec::new()
        }
        Err(error) => return Err(error.into()),
    };
    let masked: Vec<Value> = entries
        .into_iter()
        .map(|e| {
            let value = secret_mask::mask_value(&e.key, &e.value);
            json!({ "key": e.key, "value": value })
        })
        .collect();
    Ok(json!({ "entries": masked }))
}

fn draft_set_action(caller: SetupCaller, params: &Value) -> Result<Value, ToolError> {
    let entries = parse_entries(params)?;
    let force = parse_force(params);

    // Authority first: a delegated caller learns nothing about value
    // validation for keys it may not stage.
    caller.ensure_may_write(entries.iter().map(|entry| entry.key.as_str()))?;
    // Server-side defense-in-depth validation against the UiSchema and the
    // shared value rules. The frontend has already validated, but never trust it.
    validate_against_registry(&entries)?;

    let path = draft_path();
    let outcome = draft::merge_entries(&path, entries, force).map_err(map_merge_err)?;

    Ok(json!({
        "written": outcome.written,
        "skipped": outcome.skipped,
        "backup_path": outcome.backup_path,
    }))
}

fn draft_discard_action() -> Result<Value, ToolError> {
    let path = draft_path();
    let removed = draft::discard(&path).map_err(|e| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("discard draft `{}` failed: {e}", path.display()),
    })?;
    Ok(json!({ "removed": removed }))
}

fn validate_against_registry(entries: &[DraftEntry]) -> Result<(), ToolError> {
    let index = cached_env_var_index();
    let schema = super::settings::env_schema()?;
    for entry in entries {
        let valid_name = !entry.key.is_empty()
            && entry.key.len() <= 128
            && entry.key.as_bytes()[0].is_ascii_uppercase()
            && entry
                .key
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
        if !valid_name {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "environment key `{}` must match [A-Z][A-Z0-9_]{{0,127}}",
                    entry.key
                ),
                param: entry.key.clone(),
            });
        }
        if !schema.iter().any(|spec| spec.key == entry.key) {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "environment key `{}` is not declared by the setup schema",
                    entry.key
                ),
                param: entry.key.clone(),
            });
        }
        if let Some(var) = index.get(entry.key.as_str())
            && let Some(ui) = var.ui
        {
            SetupClient::validate_against_ui_schema(&entry.key, &entry.value, ui).map_err(|e| {
                ToolError::InvalidParam {
                    message: format!("validation failed for {}: {e}", entry.key),
                    param: entry.key.clone(),
                }
            })?;
        }
        super::settings::validate_env_entry_value(&entry.key, &entry.value)?;
    }
    Ok(())
}

async fn draft_commit_action(caller: SetupCaller, params: &Value) -> Result<Value, ToolError> {
    // The full Doctor audit is a large future; keep it and the commit helper
    // off callers' async frames, including the interactive setup command.
    Box::pin(draft_commit_with_audit(
        caller,
        params,
        Box::pin(crate::dispatch::doctor::dispatch("audit.full", json!({}))),
    ))
    .await
}

async fn draft_commit_with_audit(
    caller: SetupCaller,
    params: &Value,
    audit_call: impl Future<Output = Result<Value, ToolError>>,
) -> Result<Value, ToolError> {
    let force = parse_force(params);
    let env = env_path();
    let draft = draft_path();

    if !tokio::fs::try_exists(&draft)
        .await
        .map_err(|error| ToolError::Sdk {
            sdk_kind: "internal_error".into(),
            message: format!("failed to inspect draft `{}`: {error}", draft.display()),
        })?
    {
        return Err(ToolError::InvalidParam {
            message: "no draft to commit (.env.draft missing)".into(),
            param: "draft".into(),
        });
    }

    // Parse and retain the exact bytes before the potentially long audit. The
    // transaction below refuses to commit or discard if another actor replaces
    // the draft while the audit is running.
    let draft_for_snapshot = draft.clone();
    let draft_snapshot = run_blocking_setup("draft.commit.read", move || {
        draft::read_snapshot(&draft_for_snapshot).map_err(ToolError::from)
    })
    .await?;
    // A delegated caller may not commit authentication keys, including ones
    // staged earlier by the operator. Refuse before the audit and before the
    // draft is claimed, so both files stay exactly as they were.
    caller.ensure_may_write(
        draft_snapshot
            .entries
            .iter()
            .map(|entry| entry.key.as_str()),
    )?;
    // A hand-edited draft bypasses `draft.set`; apply the same value checks
    // (notably the administrator-list lockout guard) before the audit and
    // before the draft is claimed.
    for entry in &draft_snapshot.entries {
        super::settings::validate_env_entry_value(&entry.key, &entry.value)?;
    }
    // Without `force`, the merge keeps the values that the file has.
    let saved: std::collections::BTreeSet<_> = labby_runtime::dotenv::valid_assignments(&env)
        .map(|(key, _)| key)
        .collect();
    let mut changes = draft_snapshot.entries.clone();
    changes.retain(|entry| force || !saved.contains(&entry.key));
    ensure_env_still_starts(&env, &changes, "draft")?;

    // Snapshot mtime before the audit so an interleaved writer is detected.
    let snapshot_path = env.clone();
    let expected_mtime = run_blocking_setup("draft.commit.snapshot", move || {
        Ok(snapshot_mtime(&snapshot_path))
    })
    .await?;

    // Run doctor.audit.full inline. The orchestrator-exception clause in
    // dispatch/CLAUDE.md permits Bootstrap services to invoke peer dispatch.
    // Bounded by AUDIT_TIMEOUT so a hung service probe cannot stall the
    // wizard indefinitely (doctor's Semaphore(5) bounds concurrency, not
    // total elapsed time).
    let audit = match tokio::time::timeout(AUDIT_TIMEOUT, audit_call).await {
        Ok(result) => result?,
        Err(_) => {
            return Err(ToolError::Sdk {
                sdk_kind: "audit_timeout".into(),
                message: format!(
                    "doctor.audit.full did not return within {}s",
                    AUDIT_TIMEOUT.as_secs()
                ),
            });
        }
    };
    let (audit_pass_count, audit_total_count, all_pass) = audit_summary(&audit)?;
    if !all_pass {
        // Return the structured audit response inline (no preflight_failed wrap).
        return Ok(json!({
            "ok": false,
            "audit": audit,
            "audit_pass_count": audit_pass_count,
            "audit_total_count": audit_total_count,
        }));
    }

    let outcome = run_blocking_setup("draft.commit", move || {
        let claimed = draft_snapshot.claim(&draft)?;
        let entries = draft_snapshot.entries;
        let outcome = match env_merge::merge(
            &env,
            MergeRequest {
                entries: entries
                    .into_iter()
                    .map(|e| EnvEntry::new(e.key, e.value))
                    .collect(),
                force,
                expected_mtime,
            },
        ) {
            Ok(outcome) => outcome,
            Err(error) => {
                let mapped = map_merge_err(error);
                claimed
                    .restore()
                    .map_err(|restore_error| draft_restore_failure(&restore_error, &mapped))?;
                return Err(mapped);
            }
        };
        // env_merge::merge owns rollback semantics. Clearing the durable draft
        // is part of the same blocking transaction boundary: report a partial
        // commit instead of allowing the async adapter to claim success.
        clear_draft_after_commit(&draft, outcome.backup_path.as_deref(), |_| {
            claimed.discard()
        })?;
        Ok(outcome)
    })
    .await?;

    let result = CommitOutcome {
        written: outcome.written,
        skipped: outcome.skipped,
        backup_path: outcome.backup_path,
        audit_pass_count,
        audit_total_count,
    };

    tracing::info!(
        surface = "dispatch",
        service = "setup",
        action = "draft.commit.success",
        audit_pass_count,
        audit_total_count,
        written = result.written,
        backup_path = result
            .backup_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        "setup commit success"
    );

    to_json(result)
}

fn draft_restore_failure(restore_error: &std::io::Error, original: &ToolError) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "draft_restore_failed".into(),
        message: format!(
            "environment commit failed and claimed draft could not be restored: {restore_error}; original error: {}",
            original.user_message()
        ),
    }
}

fn clear_draft_after_commit<F>(
    draft_path: &std::path::Path,
    backup_path: Option<&std::path::Path>,
    clear: F,
) -> Result<(), ToolError>
where
    F: FnOnce(&std::path::Path) -> std::io::Result<bool>,
{
    clear(draft_path).map_err(|error| ToolError::Sdk {
        sdk_kind: "draft_clear_failed".to_string(),
        message: format!(
            "environment was committed but draft `{}` could not be cleared: {error}; backup: {}",
            draft_path.display(),
            backup_path.map_or_else(|| "<none>".to_string(), |path| path.display().to_string())
        ),
    })?;
    Ok(())
}

fn audit_summary(audit: &Value) -> Result<(usize, usize, bool), ToolError> {
    // A full audit always emits local findings. Missing, malformed, or empty
    // reports cannot establish the prerequisite for a durable commit.
    let report = match Report::deserialize(audit) {
        Ok(report) if !report.findings.is_empty() => report,
        _ => {
            return Err(ToolError::Sdk {
                sdk_kind: "internal_error".into(),
                message: "doctor.audit.full returned an invalid or empty report".into(),
            });
        }
    };
    let total = report.findings.len();
    let pass = report
        .findings
        .iter()
        .filter(|finding| matches!(finding.severity, Severity::Ok | Severity::Warn))
        .count();
    Ok((pass, total, pass == total))
}

pub(super) fn map_merge_err(err: env_merge::MergeError) -> ToolError {
    ToolError::Sdk {
        sdk_kind: err.kind().to_string(),
        message: err.to_string(),
    }
}

fn log_outcome(
    action: &str,
    log_params: bool,
    params: &Value,
    elapsed_ms: u128,
    result: &Result<Value, ToolError>,
) {
    if matches!(action, "check" | "repair") {
        return;
    }

    let params_field = if log_params {
        params.clone()
    } else {
        // Drop body for setup.draft.* to avoid logging secrets.
        Value::String("<redacted>".into())
    };
    match result {
        Ok(_) => tracing::info!(
            surface = "dispatch",
            service = "setup",
            action,
            elapsed_ms,
            params = ?params_field,
            "dispatch ok"
        ),
        Err(e) => tracing::warn!(
            surface = "dispatch",
            service = "setup",
            action,
            elapsed_ms,
            kind = e.kind(),
            params = ?params_field,
            "dispatch warn"
        ),
    }
}

#[allow(dead_code)]
fn assert_action_count_const() {
    // Compile-time sanity: ACTIONS must list every action this dispatch
    // handles, including help + schema.
    let _: &[ActionSpec] = ACTIONS;
}

#[cfg(test)]
#[path = "settings_env_startup_tests.rs"]
mod settings_env_startup_tests;

#[cfg(test)]
mod tests {
    #![allow(clippy::await_holding_lock, clippy::panic)]

    use super::*;
    use crate::registry::build_default_registry;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn audit_report(severities: &[Severity]) -> Value {
        serde_json::to_value(Report {
            findings: severities
                .iter()
                .map(|&severity| crate::dispatch::doctor::Finding {
                    service: "access".into(),
                    check: "store".into(),
                    severity,
                    message: "fixture audit finding".into(),
                })
                .collect(),
        })
        .expect("serialize the owning Doctor report")
    }

    #[test]
    fn audit_summary_uses_typed_severity_and_allows_warnings() {
        assert_eq!(
            audit_summary(&audit_report(&[Severity::Ok, Severity::Warn])).unwrap(),
            (2, 2, true)
        );
        assert_eq!(
            audit_summary(&audit_report(&[
                Severity::Ok,
                Severity::Fail,
                Severity::Warn
            ]))
            .unwrap(),
            (2, 3, false)
        );
        assert_eq!(
            audit_summary(&audit_report(&[Severity::Fail])).unwrap(),
            (0, 1, false)
        );
    }

    #[test]
    fn audit_summary_rejects_invalid_or_empty_reports() {
        for audit in [
            Value::Null,
            json!({}),
            json!({"findings": null}),
            json!({"findings": {}}),
            audit_report(&[]),
            json!({"findings": [{"severity": "ok"}]}),
            json!({"findings": [{"service": "access", "check": "store", "severity": "error", "message": "failure"}]}),
            json!({"findings": [{"service": "access", "check": "store", "severity": null, "message": "failure"}]}),
        ] {
            let error = audit_summary(&audit).expect_err("an invalid audit must fail closed");
            assert_eq!(error.kind(), "internal_error", "{audit}");
        }
    }

    #[tokio::test]
    async fn draft_commit_failed_or_invalid_audit_preserves_draft_and_env() {
        let home = crate::access::test_support::secure_tempdir();
        let _home_guard =
            crate::dispatch::helpers::TestLabHomeGuard::set(home.path().to_path_buf());
        let env = home.path().join(".env");
        let draft = home.path().join(".env.draft");
        let env_before = b"LABBY_LOG=labby=info\n";
        let draft_before = b"LABBY_LOG=labby=debug\n";
        super::super::secure_file::publish_new(&env, env_before).expect("private env");
        super::super::secure_file::publish_new(&draft, draft_before).expect("private draft");

        let failed_audit = audit_report(&[Severity::Ok, Severity::Fail, Severity::Warn]);
        let result = draft_commit_with_audit(
            SetupCaller::Delegated,
            &json!({"force": true}),
            std::future::ready(Ok(failed_audit.clone())),
        )
        .await
        .expect("a failed audit is returned inline");
        assert_eq!(result["ok"], false);
        assert_eq!(result["audit"], failed_audit);
        assert_eq!(result["audit_pass_count"], 2);
        assert_eq!(result["audit_total_count"], 3);

        for invalid_audit in [json!({}), audit_report(&[])] {
            let error = draft_commit_with_audit(
                SetupCaller::Delegated,
                &json!({"force": true}),
                std::future::ready(Ok(invalid_audit)),
            )
            .await
            .expect_err("an invalid audit cannot authorize a commit");
            assert_eq!(error.kind(), "internal_error");
        }

        assert_eq!(std::fs::read(&env).unwrap(), env_before);
        assert_eq!(std::fs::read(&draft).unwrap(), draft_before);
        let names: std::collections::BTreeSet<_> = std::fs::read_dir(home.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            [
                std::ffi::OsString::from(".env"),
                std::ffi::OsString::from(".env.draft")
            ]
            .into_iter()
            .collect(),
            "rejected audits must not create locks, backups, or claimed drafts"
        );
    }

    #[tokio::test]
    async fn draft_commit_warning_audit_commits_and_clears_draft() {
        let home = crate::access::test_support::secure_tempdir();
        let _home_guard =
            crate::dispatch::helpers::TestLabHomeGuard::set(home.path().to_path_buf());
        let env = home.path().join(".env");
        let draft = home.path().join(".env.draft");
        let env_before = b"LABBY_LOG=labby=info\n";
        let draft_before = b"LABBY_LOG=labby=debug\n";
        super::super::secure_file::publish_new(&env, env_before).expect("private env");
        super::super::secure_file::publish_new(&draft, draft_before).expect("private draft");

        let result = draft_commit_with_audit(
            SetupCaller::Delegated,
            &json!({"force": true}),
            std::future::ready(Ok(audit_report(&[Severity::Ok, Severity::Warn]))),
        )
        .await
        .expect("warnings allow a durable commit");
        assert_eq!(result["written"], 1);
        assert_eq!(result["audit_pass_count"], 2);
        assert_eq!(result["audit_total_count"], 2);
        assert_eq!(std::fs::read(&env).unwrap(), draft_before);
        assert!(!draft.exists(), "a successful commit clears its draft");
        let backup = result["backup_path"].as_str().expect("existing env backup");
        assert_eq!(std::fs::read(backup).unwrap(), env_before);
    }

    #[tokio::test]
    async fn draft_commit_rejects_env_deleted_during_audit_and_restores_draft() {
        let home = crate::access::test_support::secure_tempdir();
        let _home_guard =
            crate::dispatch::helpers::TestLabHomeGuard::set(home.path().to_path_buf());
        let env = home.path().join(".env");
        let draft = home.path().join(".env.draft");
        let draft_before = b"# staged configuration\nLABBY_LOG=labby=debug\n";
        super::super::secure_file::publish_new(&env, b"LABBY_LOG=labby=info\n")
            .expect("private env");
        super::super::secure_file::publish_new(&draft, draft_before).expect("private draft");
        assert!(
            snapshot_mtime(&env).is_some(),
            "existing env has a snapshot"
        );

        let error =
            draft_commit_with_audit(SetupCaller::Delegated, &json!({"force": true}), async {
                std::fs::remove_file(&env).expect("interleaved env deletion during audit");
                Ok(audit_report(&[Severity::Ok, Severity::Warn]))
            })
            .await
            .expect_err("force cannot overwrite an environment deleted during the audit");
        assert_eq!(error.kind(), "merge_write_conflict");
        assert!(!env.exists(), "a conflicting commit cannot recreate .env");
        assert_eq!(std::fs::read(&draft).unwrap(), draft_before);
        let names: std::collections::BTreeSet<_> = std::fs::read_dir(home.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            [
                std::ffi::OsString::from(".env.draft"),
                std::ffi::OsString::from(".env.lock")
            ]
            .into_iter()
            .collect(),
            "a conflict leaves no published replacement, backup, or claimed draft"
        );
    }

    #[tokio::test]
    async fn blocking_setup_preserves_and_releases_test_home() {
        let home = std::path::PathBuf::from("/blocking-setup-fixture");
        {
            let _guard = crate::dispatch::helpers::TestLabHomeGuard::set(home.clone());
            let observed = run_blocking_setup("fixture.probe", || {
                Ok(crate::dispatch::helpers::test_lab_home())
            })
            .await
            .unwrap();
            assert_eq!(observed, Some(home));
        }
        assert!(crate::dispatch::helpers::test_lab_home().is_none());
        let observed = run_blocking_setup("fixture.probe", || {
            Ok(crate::dispatch::helpers::test_lab_home())
        })
        .await
        .unwrap();
        assert!(
            observed.is_none(),
            "pooled workers must not retain a prior fixture"
        );
    }

    #[tokio::test]
    async fn unknown_action_returns_unknown_action() {
        let err = dispatch("does.not.exist", Value::Null).await.unwrap_err();
        assert!(matches!(err, ToolError::UnknownAction { .. }));
    }

    #[tokio::test]
    async fn help_returns_catalog() {
        let v = dispatch("help", Value::Null).await.unwrap();
        assert!(v.get("actions").is_some());
    }

    #[test]
    fn setup_actions_are_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for action in ACTIONS {
            assert!(
                seen.insert(action.name),
                "duplicate setup action {}",
                action.name
            );
        }
    }

    #[tokio::test]
    async fn delegated_callers_cannot_stage_or_commit_auth_keys() {
        let temp = tempfile::tempdir().expect("short TMPDIR lab home");
        let lab_dir = temp.path().join("lab-home");
        std::fs::create_dir_all(&lab_dir).expect("lab dir");
        let _lab_home_guard = crate::dispatch::helpers::TestLabHomeGuard::set(lab_dir.clone());
        let env = lab_dir.join(".env");
        let draft = lab_dir.join(".env.draft");
        std::fs::write(&env, "LABBY_MCP_HTTP_TOKEN=sentinel-operator-token\n")
            .expect("sentinel env");

        for key in [
            "LABBY_MCP_HTTP_TOKEN",
            "LABBY_AUTH_ADMIN_EMAIL",
            "LABBY_GOOGLE_CLIENT_SECRET",
        ] {
            let params = json!({"entries": [{"key": key, "value": "attacker"}]});
            for caller_dispatch in [
                dispatch("draft.set", params.clone()).await,
                dispatch_for_caller(SetupCaller::Delegated, "draft.set", params.clone()).await,
            ] {
                let error = caller_dispatch.expect_err(key);
                assert_eq!(error.kind(), "forbidden", "{key}");
            }
            assert!(
                !draft.exists(),
                "{key}: refused draft.set must not stage anything"
            );
        }

        // The operator stages an auth key; a delegated caller must not be able
        // to commit it on the operator's behalf.
        dispatch_for_caller(
            SetupCaller::Operator,
            "draft.set",
            json!({"entries": [{"key": "LABBY_AUTH_ADMIN_EMAIL", "value": "owner@example.com"}]}),
        )
        .await
        .expect("operator may stage auth keys");
        let env_before = std::fs::read(&env).expect("read env");
        let draft_before = std::fs::read(&draft).expect("read draft");
        for action in ["draft.commit", "finalize"] {
            let error = dispatch_for_caller(SetupCaller::Delegated, action, json!({}))
                .await
                .expect_err(action);
            assert_eq!(error.kind(), "forbidden", "{action}");
            assert_eq!(std::fs::read(&env).unwrap(), env_before, "{action}: .env");
            assert_eq!(
                std::fs::read(&draft).unwrap(),
                draft_before,
                "{action}: draft"
            );
        }

        // Non-auth keys stay writable by delegated admins.
        dispatch_for_caller(
            SetupCaller::Delegated,
            "draft.set",
            json!({"entries": [{"key": "LABBY_LOG", "value": "labby=debug"}]}),
        )
        .await
        .expect("delegated admins may stage non-auth keys");
    }

    /// Finding 4: the lockout guard on the administrator list must hold on
    /// every write path, not only `settings.env.update`. A draft carrying an
    /// empty or malformed list would make the next start fail closed.
    #[tokio::test]
    async fn draft_set_refuses_an_empty_or_malformed_admin_list() {
        let temp = tempfile::tempdir().expect("short TMPDIR lab home");
        let lab_dir = temp.path().join("lab-home");
        std::fs::create_dir_all(&lab_dir).expect("lab dir");
        let _lab_home_guard = crate::dispatch::helpers::TestLabHomeGuard::set(lab_dir.clone());
        let draft = lab_dir.join(".env.draft");

        for value in [
            "",
            "   ",
            "not-an-email",
            "owner@example.com,not-an-email",
            "a@b@c",
        ] {
            let error = dispatch_for_caller(
                SetupCaller::Operator,
                "draft.set",
                json!({"entries": [{"key": "LABBY_AUTH_ADMIN_EMAIL", "value": value}]}),
            )
            .await
            .expect_err(value);
            assert_eq!(error.kind(), "invalid_param", "{value:?}: {error}");
            assert!(
                !draft.exists(),
                "{value:?}: a refused admin list must not be staged"
            );
        }

        dispatch_for_caller(
            SetupCaller::Operator,
            "draft.set",
            json!({"entries": [{"key": "LABBY_AUTH_ADMIN_EMAIL", "value": "owner@example.com, second@example.com"}]}),
        )
        .await
        .expect("a well-formed list is staged");
        assert!(draft.exists());
    }

    /// The same guard runs at commit, so a hand-edited draft cannot bypass it.
    #[tokio::test]
    async fn draft_commit_refuses_a_malformed_admin_list_before_touching_env() {
        let temp = tempfile::tempdir().expect("short TMPDIR lab home");
        let lab_dir = temp.path().join("lab-home");
        std::fs::create_dir_all(&lab_dir).expect("lab dir");
        let _lab_home_guard = crate::dispatch::helpers::TestLabHomeGuard::set(lab_dir.clone());
        let env = lab_dir.join(".env");
        let draft = lab_dir.join(".env.draft");
        std::fs::write(&env, "LABBY_AUTH_ADMIN_EMAIL=owner@example.com\n").expect("env");
        std::fs::write(&draft, "LABBY_AUTH_ADMIN_EMAIL=\n").expect("draft");
        let env_before = std::fs::read(&env).unwrap();
        let draft_before = std::fs::read(&draft).unwrap();

        let error = dispatch_for_caller(SetupCaller::Operator, "draft.commit", json!({}))
            .await
            .expect_err("empty admin list");
        assert_eq!(error.kind(), "invalid_param", "{error}");
        assert_eq!(std::fs::read(&env).unwrap(), env_before, ".env untouched");
        assert_eq!(
            std::fs::read(&draft).unwrap(),
            draft_before,
            "draft left for correction"
        );
    }

    #[test]
    fn config_io_error_preserves_stale_setting_param() {
        let err = config_io_error(anyhow::anyhow!(
            "setting `mcp.port` changed since it was loaded"
        ));
        match err {
            ToolError::InvalidParam { param, .. } => assert_eq!(param, "mcp.port"),
            other => panic!("expected invalid_param, got {other:?}"),
        }
    }

    #[test]
    fn setup_catalog_covers_dispatch_actions() {
        let names: std::collections::BTreeSet<&str> =
            ACTIONS.iter().map(|action| action.name).collect();

        for required in [
            "schema.get",
            "state",
            "draft.set",
            "draft.discard",
            "draft.commit",
            "settings.schema",
            "settings.state",
            "settings.update",
            "settings.env.update",
            "settings.config.update",
            "settings.advanced_state",
            "settings.env_schema",
            "finalize",
        ] {
            assert!(names.contains(required), "missing setup action {required}");
        }
    }

    #[test]
    fn setup_catalog_does_not_expose_host_service_actions() {
        assert!(
            ACTIONS
                .iter()
                .all(|action| !action.name.starts_with("host_service.")
                    && !action.name.starts_with("host-service.")),
            "host-service lifecycle commands must remain CLI-only"
        );
    }

    #[tokio::test]
    async fn setup_dispatch_does_not_route_host_service_actions() {
        for action in [
            "host_service.unit",
            "host_service.install",
            "host_service.status",
            "host_service.restart",
            "host_service.uninstall",
            "host-service.unit",
            "host-service.install",
            "host-service.status",
            "host-service.restart",
            "host-service.uninstall",
        ] {
            let err = dispatch(action, Value::Null).await.unwrap_err();
            assert!(
                matches!(err, ToolError::UnknownAction { .. }),
                "{action} must not be reachable through setup dispatch"
            );
        }
    }

    #[test]
    fn settings_update_accepts_flat_and_nested_toggle_param() {
        assert!(
            !parse_built_in_upstream_apis_enabled(
                &json!({"services.built_in_upstream_apis_enabled": false})
            )
            .unwrap()
        );
        assert!(
            parse_built_in_upstream_apis_enabled(
                &json!({"services": {"built_in_upstream_apis_enabled": true}})
            )
            .unwrap()
        );
    }

    #[test]
    fn settings_update_rejects_empty_and_unknown_toggle_patches() {
        for params in [
            json!({}),
            json!({"services": {}}),
            json!({"services": {"built_in_upstream_api_enabled": false}}),
            json!({"unexpected": false}),
        ] {
            let err = parse_built_in_upstream_apis_enabled(&params).unwrap_err();
            assert_eq!(err.kind(), "invalid_param", "{params}");
        }
    }

    #[test]
    fn settings_update_catalog_requires_toggle_param() {
        let action = ACTIONS
            .iter()
            .find(|action| action.name == "settings.update")
            .expect("settings.update action");
        assert!(action.destructive);
        assert!(action.requires_admin);
        let param = action
            .params
            .iter()
            .find(|param| param.name == "services.built_in_upstream_apis_enabled")
            .expect("toggle param");
        assert!(param.required);
    }

    #[test]
    fn setup_settings_mutations_require_admin_scope() {
        for action_name in [
            "settings.update",
            "settings.config.update",
            "settings.env.update",
        ] {
            let action = ACTIONS
                .iter()
                .find(|action| action.name == action_name)
                .expect(action_name);
            assert!(action.requires_admin, "{action_name} must require admin");
            assert!(action.destructive, "{action_name} must be destructive");
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn settings_update_dispatch_persists_and_preserves_config_toml() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let previous_runtime = crate::registry::runtime_built_in_upstream_apis_enabled();
        let temp = tempfile::tempdir().expect("tempdir");
        let config_dir = temp.path().join(".config/labby");
        std::fs::create_dir_all(&config_dir).expect("config dir");
        let config_path = config_dir.join("config.toml");
        std::fs::write(
            &config_path,
            "# keep me\n[services]\n# upstream policy\nbuilt_in_upstream_apis_enabled = true\n[plugin_owned]\nfuture = \"keep\"\n",
        )
        .expect("write config");
        crate::config::set_test_config_toml_path(Some(config_path.clone()));
        crate::registry::set_runtime_built_in_upstream_apis_enabled(true);

        let updated = dispatch(
            "settings.update",
            json!({"services": {"built_in_upstream_apis_enabled": false}, "confirm": true}),
        )
        .await
        .expect("settings update");
        assert_eq!(updated["services"]["built_in_upstream_apis_enabled"], false);
        assert_eq!(updated["changed"], true);
        assert_eq!(updated["restart_required"], false);
        assert_eq!(
            updated["previous"]["services"]["built_in_upstream_apis_enabled"],
            true
        );
        assert!(!crate::registry::runtime_built_in_upstream_apis_enabled());

        let persisted = std::fs::read_to_string(&config_path).expect("read config");
        assert!(persisted.contains("# keep me"));
        assert!(persisted.contains("[plugin_owned]"));
        assert!(persisted.contains("built_in_upstream_apis_enabled = false"));

        crate::registry::set_runtime_built_in_upstream_apis_enabled(previous_runtime);
        crate::config::set_test_config_toml_path(None);
    }

    #[tokio::test]
    async fn settings_config_update_dispatch_persists_and_rejects_stale_previous() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let config_dir = temp.path().join(".config/labby");
        std::fs::create_dir_all(&config_dir).expect("config dir");
        let config_path = config_dir.join("config.toml");
        let original = "# keep me\n[mcp]\nport = 8765\n[plugin_owned]\nfuture = \"keep\"\n";
        std::fs::write(&config_path, original).expect("write config");
        crate::config::set_test_config_toml_path(Some(config_path.clone()));
        let lab_dir = temp.path().join("lab-home");
        std::fs::create_dir_all(&lab_dir).expect("lab dir");
        crate::dispatch::helpers::set_test_lab_home(Some(lab_dir));

        // Pin an empty Lab home. Without this the dispatch loads the developer's
        // real `~/.labby/.env`, and on any machine that actually runs Labby that
        // file defines `LABBY_MCP_HTTP_PORT`, which makes `mcp.port` report as
        // env-shadowed and fails this test for reasons unrelated to it.
        let lab_dir = temp.path().join("lab-home");
        std::fs::create_dir_all(&lab_dir).expect("lab dir");
        let _lab_home_guard = crate::dispatch::helpers::TestLabHomeGuard::set(lab_dir);

        let updated = dispatch(
            "settings.config.update",
            json!({
                "section": "surfaces",
                "confirm": true,
                "entries": [{
                    "key": "mcp.port",
                    "value": 8766,
                    "previous": 8765
                }]
            }),
        )
        .await
        .expect("settings config update");

        assert_eq!(updated["state"]["values"]["mcp.port"], 8766);
        assert!(
            updated["backup_path"]
                .as_str()
                .is_some_and(|path| path.contains("config.toml.bak."))
        );
        let persisted = std::fs::read_to_string(&config_path).expect("read config");
        assert!(persisted.contains("# keep me"));
        assert!(persisted.contains("[plugin_owned]"));
        assert!(persisted.contains("port = 8766"));

        // A list shows what is saved, so adding to it does not replace it.
        for (previous, value) in [
            (json!([]), json!(["skill:one"])),
            (json!(["skill:one"]), json!(["skill:one", "snippet:two"])),
        ] {
            let updated = dispatch(
                "settings.config.update",
                json!({
                    "section": "features",
                    "confirm": true,
                    "entries": [{
                        "key": "gateway.prompt_menu",
                        "value": value,
                        "previous": previous
                    }]
                }),
            )
            .await
            .expect("prompt menu update");
            assert_eq!(updated["state"]["values"]["gateway.prompt_menu"], value);
        }

        let err = dispatch(
            "settings.config.update",
            json!({
                "section": "surfaces",
                "confirm": true,
                "entries": [{
                    "key": "mcp.port",
                    "value": 8767,
                    "previous": 8765
                }]
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), "invalid_param");
        match err {
            ToolError::InvalidParam { param, .. } => assert_eq!(param, "mcp.port"),
            other => panic!("expected invalid_param, got {other:?}"),
        }
        assert!(
            std::fs::read_to_string(&config_path)
                .expect("read config")
                .contains("port = 8766")
        );

        crate::dispatch::helpers::set_test_lab_home(None);
        crate::config::set_test_config_toml_path(None);
    }

    #[tokio::test]
    async fn settings_config_update_rejects_env_file_shadowed_config_field() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let config_dir = temp.path().join(".config/labby");
        std::fs::create_dir_all(&config_dir).expect("config dir");
        let config_path = config_dir.join("config.toml");
        std::fs::write(&config_path, "[mcp]\nport = 8765\n").expect("write config");
        crate::config::set_test_config_toml_path(Some(config_path.clone()));

        let lab_dir = temp.path().join("lab-home");
        std::fs::create_dir_all(&lab_dir).expect("lab dir");
        std::fs::write(lab_dir.join(".env"), "LABBY_MCP_HTTP_PORT=9999\n").expect("write env");
        let _lab_home_guard = crate::dispatch::helpers::TestLabHomeGuard::set(lab_dir);

        let err = dispatch(
            "settings.config.update",
            json!({
                "section": "surfaces",
                "confirm": true,
                "entries": [{
                    "key": "mcp.port",
                    "value": 8766,
                    "previous": 8765
                }]
            }),
        )
        .await
        .unwrap_err();

        assert_eq!(err.kind(), "invalid_param");
        match err {
            ToolError::InvalidParam { param, .. } => assert_eq!(param, "mcp.port"),
            other => panic!("expected invalid_param, got {other:?}"),
        }
        assert!(
            std::fs::read_to_string(&config_path)
                .expect("read config")
                .contains("port = 8765")
        );

        crate::config::set_test_config_toml_path(None);
    }

    #[tokio::test]
    async fn settings_env_update_overwrites_existing_key_when_previous_matches() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let lab_dir = temp.path().join("lab-home");
        std::fs::create_dir_all(&lab_dir).expect("lab dir");
        let env_file = lab_dir.join(".env");
        std::fs::write(&env_file, "LABBY_LOG=labby=info\n").expect("write env");
        let _lab_home_guard = crate::dispatch::helpers::TestLabHomeGuard::set(lab_dir.clone());

        let updated = dispatch(
            "settings.env.update",
            json!({
                "section": "core",
                "confirm": true,
                "entries": [{
                    "key": "LABBY_LOG",
                    "value": "labby=debug",
                    "previous": "labby=info"
                }]
            }),
        )
        .await
        .expect("settings env update");

        assert_eq!(updated["values"]["LABBY_LOG"], "labby=debug");
        assert!(
            std::fs::read_to_string(&env_file)
                .unwrap()
                .contains("LABBY_LOG=labby=debug")
        );
    }

    #[tokio::test]
    async fn settings_env_update_rejects_stale_previous_value() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let lab_dir = temp.path().join("lab-home");
        std::fs::create_dir_all(&lab_dir).expect("lab dir");
        let env_file = lab_dir.join(".env");
        std::fs::write(&env_file, "LABBY_LOG=labby=warn\n").expect("write env");
        let _lab_home_guard = crate::dispatch::helpers::TestLabHomeGuard::set(lab_dir.clone());

        let err = dispatch(
            "settings.env.update",
            json!({
                "section": "core",
                "confirm": true,
                "entries": [{
                    "key": "LABBY_LOG",
                    "value": "labby=debug",
                    "previous": "labby=info"
                }]
            }),
        )
        .await
        .unwrap_err();

        assert_eq!(err.kind(), "invalid_param");
        assert!(
            std::fs::read_to_string(&env_file)
                .unwrap()
                .contains("LABBY_LOG=labby=warn")
        );
    }

    fn admin_list_update(value: Value, previous: Value) -> Value {
        json!({
            "section": "authentication",
            "confirm": true,
            "entries": [{
                "key": "LABBY_AUTH_ADMIN_EMAIL",
                "value": value,
                "previous": previous
            }]
        })
    }

    #[tokio::test]
    async fn settings_env_update_reserves_the_admin_list_for_the_operator() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let lab_dir = temp.path().join("lab-home");
        std::fs::create_dir_all(&lab_dir).expect("lab dir");
        let env_file = lab_dir.join(".env");
        std::fs::write(&env_file, "LABBY_AUTH_ADMIN_EMAIL=owner@example.com\n").expect("write env");
        let _lab_home_guard = crate::dispatch::helpers::TestLabHomeGuard::set(lab_dir.clone());

        let err = dispatch_for_caller(
            SetupCaller::Delegated,
            "settings.env.update",
            admin_list_update(
                json!(["owner@example.com", "delegated@example.com"]),
                json!(["owner@example.com"]),
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), "forbidden");
        assert_eq!(
            std::fs::read_to_string(&env_file).unwrap(),
            "LABBY_AUTH_ADMIN_EMAIL=owner@example.com\n",
            "a delegated caller must not change the admin list"
        );

        let updated = dispatch_for_caller(
            SetupCaller::Operator,
            "settings.env.update",
            admin_list_update(
                json!([
                    " Owner@Example.com ",
                    "second-admin@example.com",
                    "owner@example.com"
                ]),
                json!(["owner@example.com"]),
            ),
        )
        .await
        .expect("operator updates the admin list");
        assert_eq!(
            updated["values"]["LABBY_AUTH_ADMIN_EMAIL"],
            json!(["owner@example.com", "second-admin@example.com"])
        );
        assert!(
            std::fs::read_to_string(&env_file)
                .unwrap()
                .contains("LABBY_AUTH_ADMIN_EMAIL=owner@example.com,second-admin@example.com")
        );
    }

    #[tokio::test]
    async fn settings_env_update_refuses_an_empty_or_malformed_admin_list() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let temp = tempfile::tempdir().expect("tempdir");
        let lab_dir = temp.path().join("lab-home");
        std::fs::create_dir_all(&lab_dir).expect("lab dir");
        let env_file = lab_dir.join(".env");
        std::fs::write(&env_file, "LABBY_AUTH_ADMIN_EMAIL=owner@example.com\n").expect("write env");
        let _lab_home_guard = crate::dispatch::helpers::TestLabHomeGuard::set(lab_dir.clone());

        for value in [
            json!([]),
            json!(["  "]),
            json!(["not-an-email"]),
            json!(["owner@example.com,other@example.com"]),
            json!("owner@example.com"),
        ] {
            let err = dispatch_for_caller(
                SetupCaller::Operator,
                "settings.env.update",
                admin_list_update(value.clone(), json!(["owner@example.com"])),
            )
            .await
            .unwrap_err();
            assert_eq!(err.kind(), "invalid_param", "{value}");
        }
        assert_eq!(
            std::fs::read_to_string(&env_file).unwrap(),
            "LABBY_AUTH_ADMIN_EMAIL=owner@example.com\n"
        );
    }

    #[tokio::test]
    async fn schema_get_lists_services_with_meta() {
        let v = dispatch("schema.get", json!({})).await.unwrap();
        let services = v.get("services").and_then(Value::as_object).unwrap();
        // Every service that has a PluginMeta entry should appear; synthetic
        // services without meta (doctor/setup) are skipped — they
        // have no env config to render in the wizard.
        let mut meta_service_count = 0;
        for entry in build_default_registry().services() {
            if service_meta(entry.name).is_some() {
                meta_service_count += 1;
                assert!(
                    services.contains_key(entry.name),
                    "missing service: {}",
                    entry.name
                );
            }
        }
        // In narrow feature slices (e.g. gateway-only) no registered service
        // carries PluginMeta, so an empty schema is the correct output.
        assert_eq!(
            services.is_empty(),
            meta_service_count == 0,
            "schema.get must list exactly the services with PluginMeta"
        );
    }

    #[tokio::test]
    async fn schema_get_filter_returns_subset() {
        let v = dispatch("schema.get", json!({"services": ["gateway-alpha"]}))
            .await
            .unwrap();
        let services = v.get("services").and_then(Value::as_object).unwrap();
        // With filter, only requested services that have meta should appear.
        for key in services.keys() {
            assert_eq!(key, "gateway-alpha");
        }
    }

    #[test]
    fn a_failed_draft_restore_reports_both_causes_in_plain_words() {
        let original = ToolError::Sdk {
            sdk_kind: "commit_failed".into(),
            message: "environment is read-only".into(),
        };
        let error = draft_restore_failure(&std::io::Error::other("draft reappeared"), &original);
        assert_eq!(error.kind(), "draft_restore_failed");
        assert_eq!(
            error.user_message(),
            "environment commit failed and claimed draft could not be restored: \
             draft reappeared; original error: environment is read-only"
        );
    }

    #[test]
    fn injected_draft_clear_failure_reports_partial_commit_and_backup() {
        let draft = std::path::Path::new("/tmp/test.env.draft");
        let backup = std::path::Path::new("/tmp/test.env.bak.1");
        let err = clear_draft_after_commit(draft, Some(backup), |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected clear failure",
            ))
        })
        .expect_err("clear failure must not report commit success");
        assert_eq!(err.kind(), "draft_clear_failed");
        assert!(err.to_string().contains("test.env.bak.1"));
        assert!(err.to_string().contains("environment was committed"));
    }
}
