//! Reload the running gateway when `config.toml` or the `.env` beside it is saved.
//!
//! The watcher observes the directory that holds `config.toml`, so editors that
//! save by renaming a temp file over the original are still seen. Bursts of
//! events are coalesced, and a save that leaves both files byte-for-byte
//! unchanged does nothing. Each real change runs the same validated reconcile as
//! `gateway.reload`, but reconnects only the upstreams whose configuration or
//! resolved credential changed, so Labby's own config writes are cheap no-ops.
//!
//! The whole file is validated first, exactly as at startup. If any section is
//! invalid, nothing is applied and the running configuration stays in force; the
//! warning names the bad key and line but never its value.
//!
//! Outside the gateway slice, `[log].filter` and
//! `[services].built_in_upstream_apis_enabled`, `[mcp.extensions]` and `[[skills.sources]]` apply live. Every other section
//! the daemon reads at startup is named in a warning until Labby restarts.
//!
//! Set `LABBY_CONFIG_WATCH=0` to turn the watcher off; SIGUSR1 and
//! `gateway.reload` keep working.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use labby_gateway::gateway::manager::GatewayManager;
use labby_runtime::gateway_config::GatewayConfig;
use notify::{EventKind, RecursiveMode, Watcher as _};
use tokio::sync::mpsc;

use crate::log_fmt::live_filter::{FilterUpdate, apply_config_log_filter};

/// Quiet period that ends a burst of file events.
const DEBOUNCE: Duration = Duration::from_millis(400);
/// How long the watcher waits for a reload before logging it as backgrounded.
const RELOAD_WAIT: Duration = Duration::from_secs(20);
/// Origin recorded on reloads the watcher starts.
const ORIGIN: &str = "config_watch";

/// Top-level `config.toml` keys a running daemon applies without a restart, or
/// never reads at all (CLI-only preferences and file metadata).
const LIVE_TOP_LEVEL_KEYS: &[&str] = &[
    // Gateway slice, applied by the reconcile.
    "code_mode",
    "mcp_apps",
    "upstream_request_timeout_ms",
    "upstream_relay_timeout_ms",
    "upstream",
    "upstream_import_tombstones",
    "upstream_pending",
    "loadouts",
    "protected_mcp_routes",
    "gateway",
    // Git skill sources, applied by `skills::git_sources::reconfigure`.
    "skills",
    // Read on demand or only by CLI commands.
    "config_version",
    "cli",
    "output",
    "setup",
];

/// Keys inside otherwise restart-bound tables that the watcher applies live.
const LIVE_NESTED_KEYS: &[(&str, &str)] = &[
    ("log", "filter"),
    ("mcp", "extensions"),
    ("services", "built_in_upstream_apis_enabled"),
];

/// `.env` names that a daemon reads only when it starts. One that ends in `_`
/// stands for every name that begins with it. Listed in `docs/runtime/CONFIG.md`.
const STARTUP_ENV_NAMES: &[&str] = &[
    // Sign-in and the public address.
    "LABBY_ADMIN_ENABLED",
    "LABBY_AUTHELIA_",
    "LABBY_AUTH_",
    "LABBY_GOOGLE_",
    "LABBY_LINEAR_CLIENT_ID",
    "LABBY_LINEAR_MCP_UPSTREAM",
    "LABBY_LINEAR_MCP_URL",
    "LABBY_LINEAR_WORKSPACE_ID",
    "LABBY_MCP_TEAM_",
    "LABBY_OAUTH_ENCRYPTION_KEY",
    "LABBY_OIDC_",
    "LABBY_PUBLIC_URL",
    "LABBY_TOKEN_ENCRYPTION_KEY",
    // Listener, hosts and web UI.
    "LABBY_CORS_ORIGINS",
    "LABBY_HOST_VALIDATION_DISABLED",
    "LABBY_MCP_ALLOWED_HOSTS",
    "LABBY_MCP_GATEWAY_URL",
    "LABBY_MCP_HTTP_",
    "LABBY_MCP_NO_BUNDLED_SKILLS",
    "LABBY_MCP_TRANSPORT",
    "LABBY_MCP_UNIX_",
    "LABBY_WEB_",
    // Limits, logs and Code Mode.
    "LABBY_CODE_MODE_",
    "LABBY_CONFIG_WATCH",
    "LABBY_GATEWAY_MCP_LIST_WARM_TIMEOUT_MS",
    "LABBY_GATEWAY_USAGE_DISABLED",
    "LABBY_GW_UPSTREAM_MAX_IN_FLIGHT",
    "LABBY_GW_UPSTREAM_STDERR",
    "LABBY_LOG",
    "LABBY_LOG_",
    "LABBY_MCP_CATALOG_",
    "LABBY_PROTECTED_MCP_CONNECT_TIMEOUT_SECS",
    "LABBY_STDIO_OAUTH_CALLBACK_PORT",
    "LABBY_STDIO_SANDBOX_",
    "LABBY_UPSTREAM_DISCOVERY_CONCURRENCY",
    "LABBY_UPSTREAM_MAX_RESPONSE_BYTES",
    "LABBY_UPSTREAM_MAX_TOOLS",
];

/// Whether `LABBY_CONFIG_WATCH` leaves the watcher on (default: on).
fn watch_enabled() -> bool {
    std::env::var("LABBY_CONFIG_WATCH").map_or(true, |value| {
        !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

/// Start watching `config_path` and the `.env` beside it for the life of the process.
pub(crate) fn spawn(manager: Arc<GatewayManager>, config_path: PathBuf) {
    if !watch_enabled() {
        tracing::info!(
            surface = "cli",
            action = "config.watch",
            "config.toml watcher disabled by LABBY_CONFIG_WATCH; use SIGUSR1 or `labby gateway reload`"
        );
        return;
    }
    let Some(dir) = config_path.parent().map(Path::to_path_buf) else {
        return;
    };
    let env_path = config_path.with_file_name(".env");
    let watched: Vec<PathBuf> = vec![config_path.clone(), env_path.clone()];
    let (tx, rx) = mpsc::channel::<()>(1);
    let initial = tx.clone();
    let watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        let Ok(event) = result else { return };
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        if event.paths.iter().any(|path| {
            watched
                .iter()
                .any(|target| path.file_name() == target.file_name())
        }) {
            // A full channel already has a pending wake-up; dropping is fine.
            let _ = tx.try_send(());
        }
    });
    let mut watcher = match watcher {
        Ok(watcher) => watcher,
        Err(error) => {
            tracing::warn!(
                surface = "cli",
                action = "config.watch",
                error = %error,
                "config.toml watcher could not start; use SIGUSR1 or `labby gateway reload` after edits"
            );
            return;
        }
    };
    if let Err(error) = watcher.watch(&dir, RecursiveMode::NonRecursive) {
        tracing::warn!(
            surface = "cli",
            action = "config.watch",
            dir = %dir.display(),
            error = %error,
            "config.toml watcher could not watch its directory; use SIGUSR1 or `labby gateway reload` after edits"
        );
        return;
    }
    tracing::info!(
        surface = "cli",
        action = "config.watch",
        path = %config_path.display(),
        "watching config.toml and .env; saved edits reload the gateway"
    );
    let state = WatchState::new(&config_path, &env_path);
    // A save between the startup load and this baseline would otherwise
    // count as already seen. One reconcile now catches it; a reconcile of
    // the file the gateway already runs changes nothing.
    let _ = initial.try_send(());
    tokio::spawn(async move {
        // Keep the OS watcher alive for as long as the loop runs.
        let _watcher = watcher;
        run(manager, config_path, env_path, rx, state).await;
    });
}

struct WatchState {
    /// Bytes of both files when they were last handled.
    last_seen: (Option<Vec<u8>>, Option<Vec<u8>>),
    /// Whether `config.toml` has existed since the start.
    config_seen: bool,
    /// The startup file's restart-bound settings, which stay in force until restart.
    startup: toml::Table,
    /// Restart-bound sections reported by the previous change.
    reported: BTreeSet<String>,
    /// The startup `.env`, whose restart-bound values stay in force until restart.
    startup_env: BTreeMap<String, String>,
    /// Restart-bound `.env` names reported by the previous change.
    reported_env: BTreeSet<String>,
    /// Upstreams whose `secret_env` value changed and that no reload has
    /// reconnected yet, kept across refused or failed reloads.
    pending_credentials: BTreeSet<String>,
}

impl WatchState {
    fn new(config_path: &Path, env_path: &Path) -> Self {
        let config = std::fs::read(config_path).ok();
        let startup = config
            .as_deref()
            .and_then(|raw| std::str::from_utf8(raw).ok())
            .and_then(|raw| raw.parse::<toml::Table>().ok())
            .unwrap_or_default();
        let env = std::fs::read(env_path).ok();
        Self {
            // An empty placeholder until the first reconcile, so the startup
            // pass always validates and reconciles the file on disk.
            last_seen: (config.as_ref().map(|_| Vec::new()), env.clone()),
            config_seen: config.is_some(),
            startup,
            reported: BTreeSet::new(),
            startup_env: dotenv_values(env.as_deref()),
            reported_env: BTreeSet::new(),
            pending_credentials: BTreeSet::new(),
        }
    }
}

async fn run(
    manager: Arc<GatewayManager>,
    config_path: PathBuf,
    env_path: PathBuf,
    mut rx: mpsc::Receiver<()>,
    mut state: WatchState,
) {
    while rx.recv().await.is_some() {
        // Wait for the burst (truncate, write, rename, chmod...) to settle.
        while tokio::time::timeout(DEBOUNCE, rx.recv()).await == Ok(Some(())) {}
        let current = (
            std::fs::read(&config_path).ok(),
            std::fs::read(&env_path).ok(),
        );
        if current == state.last_seen {
            continue;
        }
        // `gateway.update` already reconnected and revoked for the `.env` it
        // wrote; replaying its keys would restart the new children again.
        let managed_keys = take_managed_env_keys(current.1.as_deref());
        let mut changed_env_keys =
            changed_dotenv_keys(state.last_seen.1.as_deref(), current.1.as_deref());
        changed_env_keys.retain(|key| !managed_keys.contains(key));
        state.config_seen |= current.0.is_some();
        report_restart_bound_env(&mut state, current.1.as_deref());
        state.last_seen = current;
        // Resolve against the running config now, so a rotation saved while
        // config.toml is invalid is still applied once the file is fixed.
        state.pending_credentials.extend(secret_env_upstreams(
            &manager.current_config().await,
            &changed_env_keys,
        ));
        // Validate the whole file before every reload, including one started
        // by an `.env` save: the gateway reconcile reads only its own slice, so
        // it must never pick up a file that failed validation earlier. The
        // reconcile itself revalidates the exact text it applies, under the
        // gateway's mutation lock, so a save racing this one cannot slip in.
        if let Err(error) = check_config(&config_path, state.config_seen) {
            tracing::warn!(
                surface = "cli",
                action = "config.watch",
                error = %format!("{error:#}"),
                "{}", validation_failure_message(&error)
            );
            continue;
        }
        let credentials_changed = state.pending_credentials.iter().cloned().collect();
        // Host settings follow the reload's final result, and come from the
        // exact text it applied, never from this earlier read.
        if let Some(applied) = reload_gateway(&manager, credentials_changed).await {
            state.pending_credentials.clear();
            apply_host_sections(&applied, &mut state);
            if let Some(relay) = crate::dispatch::agent_host::relay::installation_relay() {
                relay.settings_changed().await;
            }
        }
    }
}

/// Stages host state from the exact text the gateway reconciles, under its
/// mutation lock, and reports the reload's terminal outcome.
struct WatchHost {
    /// The service registry setting to restore unless the reload applies.
    registry_before: Option<bool>,
    /// The MCP extension switches to restore unless the reload applies.
    extensions_before: Option<labby_runtime::mcp_extensions::PreviousSwitches>,
    /// Set when this save changed one of those switches.
    extensions_changed: Arc<AtomicBool>,
    applied: Option<(crate::config::LabConfig, toml::Table)>,
    done: Option<tokio::sync::oneshot::Sender<Option<(crate::config::LabConfig, toml::Table)>>>,
}

impl labby_gateway::gateway::manager::FileChangeHost for WatchHost {
    fn prepare(&mut self, raw: &str) -> Result<(), String> {
        let config = crate::config::parse_snapshot(raw)
            .map_err(|error| format!("config.toml is invalid: {error:#}"))?;
        let table = raw
            .parse::<toml::Table>()
            .map_err(|error| format!("config.toml is invalid: {error}"))?;
        // The reconcile publishes the service registry, so a newly enabled
        // built-in API set must be live before it runs.
        let wanted = config.services.built_in_upstream_apis_enabled;
        let current = crate::registry::runtime_built_in_upstream_apis_enabled();
        if wanted != current {
            crate::dispatch::setup::refresh_built_in_upstream_registry(wanted);
            self.registry_before = Some(current);
        }
        // Ownership of an extension shapes the catalog the reconcile publishes.
        let before = labby_runtime::mcp_extensions::install(&config.mcp.extensions);
        if before != labby_runtime::mcp_extensions::switches() {
            self.extensions_changed.store(true, Ordering::Release);
        }
        self.extensions_before.get_or_insert(before);
        self.applied = Some((config, table));
        Ok(())
    }

    fn finish(mut self: Box<Self>, applied: bool) {
        let result = if applied {
            if self.registry_before.take().is_some() {
                tracing::info!(
                    surface = "cli",
                    action = "config.watch",
                    "applied [services].built_in_upstream_apis_enabled from config.toml"
                );
            }
            self.extensions_before = None;
            self.applied.take()
        } else {
            None
        };
        if let Some(done) = self.done.take() {
            drop(done.send(result));
        }
        // Dropping `self` restores the registry when the reload did not apply.
    }
}

impl Drop for WatchHost {
    fn drop(&mut self) {
        if let Some(previous) = self.registry_before.take() {
            crate::dispatch::setup::refresh_built_in_upstream_registry(previous);
        }
        if let Some(previous) = self.extensions_before.take() {
            labby_runtime::mcp_extensions::restore(previous);
        }
    }
}

fn validation_failure_message(error: &anyhow::Error) -> &'static str {
    match io_error_kind(error) {
        Some(ErrorKind::NotFound) => {
            "config.toml is gone; nothing was reloaded and the running config stays in force"
        }
        Some(_) => {
            "config.toml could not be read; nothing was reloaded and the running config stays in force"
        }
        None => {
            "config.toml is invalid; nothing was reloaded and the running config stays in force"
        }
    }
}

#[cfg(test)]
#[path = "watch_validation_test.rs"]
mod validation_tests;

#[cfg(test)]
#[path = "watch_env_test.rs"]
mod env_tests;

#[cfg(test)]
#[path = "watch_extensions_test.rs"]
mod extensions_tests;

/// Whether the files can be reloaded. `config.toml` is optional, so one that
/// never existed counts as empty, as at startup. One that has gone is refused:
/// reloading it as empty would remove every configured server.
fn check_config(config_path: &Path, config_seen: bool) -> anyhow::Result<()> {
    match validated_config(config_path) {
        Err(error) if !config_seen && io_error_kind(&error) == Some(ErrorKind::NotFound) => Ok(()),
        checked => checked.map(drop),
    }
}

fn io_error_kind(error: &anyhow::Error) -> Option<ErrorKind> {
    error
        .downcast_ref::<std::io::Error>()
        .map(std::io::Error::kind)
}

/// Read and fully validate `config.toml`, the same checks startup runs.
fn validated_config(config_path: &Path) -> anyhow::Result<(crate::config::LabConfig, toml::Table)> {
    let raw = std::fs::read_to_string(config_path)?;
    let config = crate::config::parse_snapshot(&raw)?;
    let table = raw.parse::<toml::Table>()?;
    Ok((config, table))
}

/// Apply the live non-gateway settings and report restart-bound sections that changed.
fn apply_host_sections(
    (config, table): &(crate::config::LabConfig, toml::Table),
    state: &mut WatchState,
) {
    match apply_config_log_filter(config.log.filter.as_deref()) {
        FilterUpdate::Applied => tracing::info!(
            surface = "cli",
            action = "config.watch",
            "applied [log].filter from config.toml"
        ),
        FilterUpdate::Invalid(error) => tracing::warn!(
            surface = "cli",
            action = "config.watch",
            error = %error,
            "[log].filter in config.toml is invalid; keeping the previous log filter"
        ),
        FilterUpdate::Unchanged | FilterUpdate::NotConfigOwned => {}
    }

    #[cfg(feature = "skills")]
    drop(crate::skills::git_sources::reconfigure(&config.skills));

    let pending = restart_bound_changes(&state.startup, table);
    if !pending.is_empty() && pending != state.reported {
        let sections: Vec<&str> = pending.iter().map(String::as_str).collect();
        tracing::warn!(
            surface = "cli",
            action = "config.watch",
            sections = ?sections,
            "config.toml changed settings that apply only after Labby restarts"
        );
    }
    state.reported = pending;
}

/// Name the `.env` settings that differ from the ones in force and that a reload
/// cannot apply. Values never reach the log.
fn report_restart_bound_env(state: &mut WatchState, env: Option<&[u8]>) {
    // The reload refuses and reports a file that does not parse.
    if dotenvy::from_read_iter(env.unwrap_or_default()).any(|entry| entry.is_err()) {
        return;
    }
    let current = dotenv_values(env);
    let pending: BTreeSet<String> = state
        .startup_env
        .keys()
        .chain(current.keys())
        .filter(|name| state.startup_env.get(*name) != current.get(*name))
        .filter(|name| read_only_at_startup(name))
        // The process environment decides these, before and after a restart.
        .filter(|name| !labby_gateway::upstream::auth::environment_key_overrides_dotenv(name))
        .cloned()
        .collect();
    if !pending.is_empty() && pending != state.reported_env {
        tracing::warn!(
            surface = "cli",
            action = "config.watch",
            names = ?pending,
            ".env changed settings that apply only after Labby restarts"
        );
    }
    state.reported_env = pending;
}

fn read_only_at_startup(name: &str) -> bool {
    STARTUP_ENV_NAMES
        .iter()
        .any(|known| name == *known || (known.ends_with('_') && name.starts_with(known)))
}

/// `.env` keys added, removed or given a new value between two file versions.
fn changed_dotenv_keys(before: Option<&[u8]>, after: Option<&[u8]>) -> BTreeSet<String> {
    let (before, after) = (dotenv_values(before), dotenv_values(after));
    before
        .keys()
        .chain(after.keys())
        .filter(|key| before.get(*key) != after.get(*key))
        .cloned()
        .collect()
}

/// Parse `.env` text; the first occurrence of a key wins, matching
/// credential resolution.
fn dotenv_values(bytes: Option<&[u8]>) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    if let Some(bytes) = bytes {
        for (key, value) in dotenvy::from_read_iter(bytes).filter_map(Result::ok) {
            values.entry(key).or_insert(value);
        }
    }
    values
}

/// Credential values that managed writes already applied (reconnecting and
/// revoking as needed), keyed by `.env` name. `None` records a removal.
static MANAGED_ENV_VALUES: std::sync::Mutex<BTreeMap<String, Option<String>>> =
    std::sync::Mutex::new(BTreeMap::new());

/// Record the values a managed credential write just applied, so the watcher
/// does not apply the same change a second time.
pub(crate) fn acknowledge_managed_env_write(
    env_path: &Path,
    keys: impl IntoIterator<Item = String>,
) {
    let values = dotenv_values(std::fs::read(env_path).ok().as_deref());
    let mut managed = MANAGED_ENV_VALUES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // An earlier acknowledgment holds only while its value survives; a hand
    // edit in between makes it a change the watcher must still apply.
    managed.retain(|key, applied| values.get(key) == applied.as_ref());
    for key in keys {
        let applied = values.get(&key).cloned();
        managed.insert(key, applied);
    }
}

/// The keys whose value in `current` is exactly what a managed write applied.
/// Acknowledgments are consumed; any other changed key, including a hand edit
/// that landed in the same file, is diffed as usual.
fn take_managed_env_keys(current: Option<&[u8]>) -> BTreeSet<String> {
    let acknowledged = std::mem::take(
        &mut *MANAGED_ENV_VALUES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    if acknowledged.is_empty() {
        return BTreeSet::new();
    }
    let values = dotenv_values(current);
    acknowledged
        .into_iter()
        .filter(|(key, applied)| values.get(key) == applied.as_ref())
        .map(|(key, _)| key)
        .collect()
}

/// Upstreams whose stdio `secret_env` reads one of `changed_keys`. The pool
/// observes bearer and header credentials itself, but not these, so they are
/// named explicitly to make the reload restart their children.
/// Keys whose `.env` value is shadowed by a process override are left out:
/// their effective credential did not change, so their children keep running.
fn secret_env_upstreams(config: &GatewayConfig, changed_keys: &BTreeSet<String>) -> Vec<String> {
    secret_env_upstreams_with(config, changed_keys, |key| {
        labby_gateway::upstream::auth::environment_key_overrides_dotenv(key)
    })
}

fn secret_env_upstreams_with(
    config: &GatewayConfig,
    changed_keys: &BTreeSet<String>,
    overridden: impl Fn(&str) -> bool,
) -> Vec<String> {
    let changed_keys: BTreeSet<&String> =
        changed_keys.iter().filter(|key| !overridden(key)).collect();
    if changed_keys.is_empty() {
        return Vec::new();
    }
    config
        .upstream
        .iter()
        .filter(|upstream| {
            upstream.secret_env.values().any(|credential| {
                changed_keys.iter().any(|key| {
                    labby_runtime::helpers::environment_names_equal_with_case(
                        key,
                        credential,
                        cfg!(windows),
                    )
                })
            })
        })
        .map(|upstream| upstream.name.clone())
        .collect()
}

/// Waits for the reload's terminal outcome, including one that finishes in
/// the background, and returns the applied config when it succeeded.
async fn reload_gateway(
    manager: &GatewayManager,
    credentials_changed: Vec<String>,
) -> Option<(crate::config::LabConfig, toml::Table)> {
    let (done, finished) = tokio::sync::oneshot::channel();
    let extensions_changed = Arc::new(AtomicBool::new(false));
    let host = WatchHost {
        registry_before: None,
        extensions_before: None,
        extensions_changed: Arc::clone(&extensions_changed),
        applied: None,
        done: Some(done),
    };
    match manager
        .reload_after_file_change(ORIGIN, RELOAD_WAIT, credentials_changed, Box::new(host))
        .await
    {
        Ok(outcome) => tracing::info!(
            surface = "cli",
            action = "config.watch",
            completed = outcome.completed,
            tools_changed = outcome.diff.as_ref().is_some_and(|diff| diff.tools_changed),
            "config.toml change reloaded the gateway"
        ),
        Err(error) => tracing::warn!(
            surface = "cli",
            action = "config.watch",
            error = %error,
            "config.toml change was not applied; the running gateway keeps its previous config"
        ),
    }
    let applied = finished.await.ok().flatten();
    // The reconcile compares only the gateway's own settings, so a saved
    // extension switch would otherwise change what is listed without a word.
    if applied.is_some() && extensions_changed.load(Ordering::Acquire) {
        manager.notify_mcp_extensions_changed();
    }
    applied
}

/// Top-level sections whose restart-bound settings differ from the startup file.
fn restart_bound_changes(startup: &toml::Table, current: &toml::Table) -> BTreeSet<String> {
    startup
        .keys()
        .chain(current.keys())
        .filter(|key| !LIVE_TOP_LEVEL_KEYS.contains(&key.as_str()))
        .filter(|key| {
            restart_bound_value(key, startup.get(*key))
                != restart_bound_value(key, current.get(*key))
        })
        .cloned()
        .collect()
}

/// `value` without the nested keys the watcher applies live.
fn restart_bound_value(key: &str, value: Option<&toml::Value>) -> Option<toml::Value> {
    let mut value = value?.clone();
    if let toml::Value::Table(table) = &mut value {
        for (section, nested) in LIVE_NESTED_KEYS {
            if *section == key {
                table.remove(*nested);
            }
        }
        if table.is_empty() {
            return None;
        }
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(raw: &str) -> toml::Table {
        raw.parse().unwrap()
    }

    #[test]
    fn gateway_and_live_nested_edits_need_no_restart() {
        let startup = table(
            "upstream_request_timeout_ms = 30000\n[log]\nfilter = \"info\"\n[services]\nbuilt_in_upstream_apis_enabled = false\n[[upstream]]\nname = \"a\"\nurl = \"https://a.example\"\n",
        );
        let current = table(
            "upstream_request_timeout_ms = 60000\n[log]\nfilter = \"debug\"\n[services]\nbuilt_in_upstream_apis_enabled = true\n[gateway]\nauto_reconnect = true\n",
        );
        assert!(restart_bound_changes(&startup, &current).is_empty());
    }

    #[test]
    fn startup_only_sections_are_named() {
        let startup = table("[mcp]\nport = 8765\n[log]\nfilter = \"info\"\nformat = \"text\"\n");
        let current = table(
            "[mcp]\nport = 9000\n[log]\nfilter = \"info\"\nformat = \"json\"\n[auth]\nmode = \"oauth\"\n",
        );
        let changed: Vec<String> = restart_bound_changes(&startup, &current)
            .into_iter()
            .collect();
        assert_eq!(changed, ["auth", "log", "mcp"]);
    }

    #[test]
    fn a_rotated_secret_env_value_names_its_stdio_upstream() {
        let changed = changed_dotenv_keys(
            Some(b"GITHUB_PAT=old\nUNCHANGED=same\nREMOVED=x\n"),
            Some(b"GITHUB_PAT=new\nUNCHANGED=same\nADDED=y\n"),
        );
        // A later duplicate is ignored by credential resolution, so editing
        // the first occurrence is the change that counts.
        let duplicate = changed_dotenv_keys(Some(b"DUP=a\nDUP=z\n"), Some(b"DUP=b\nDUP=z\n"));
        assert!(duplicate.contains("DUP"));

        // A managed write is consumed once, and only by the exact bytes it wrote.
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join(".env");
        std::fs::write(&env, "GITHUB_PAT=managed\n").unwrap();
        acknowledge_managed_env_write(&env, ["GITHUB_PAT".to_owned()]);
        assert_eq!(
            take_managed_env_keys(Some(b"GITHUB_PAT=managed\nOTHER=hand\n")),
            BTreeSet::from(["GITHUB_PAT".to_owned()])
        );
        assert!(take_managed_env_keys(Some(b"GITHUB_PAT=managed\n")).is_empty());

        // A hand edit between two managed writes drops the first acknowledgment.
        acknowledge_managed_env_write(&env, ["GITHUB_PAT".to_owned()]);
        std::fs::write(&env, "GITHUB_PAT=hand\nOTHER_PAT=managed\n").unwrap();
        acknowledge_managed_env_write(&env, ["OTHER_PAT".to_owned()]);
        assert_eq!(
            take_managed_env_keys(Some(b"GITHUB_PAT=hand\nOTHER_PAT=managed\n")),
            BTreeSet::from(["OTHER_PAT".to_owned()])
        );
        let changed_names: Vec<&str> = changed.iter().map(String::as_str).collect();
        assert_eq!(changed_names, ["ADDED", "GITHUB_PAT", "REMOVED"]);

        let config: GatewayConfig = toml::from_str(
            "[[upstream]]\nname = \"github\"\ncommand = \"github-mcp\"\n[upstream.secret_env]\nGITHUB_TOKEN = \"GITHUB_PAT\"\n\n[[upstream]]\nname = \"other\"\ncommand = \"other-mcp\"\n[upstream.secret_env]\nOTHER_TOKEN = \"UNCHANGED\"\n",
        )
        .unwrap();
        assert_eq!(
            secret_env_upstreams_with(&config, &changed, |_| false),
            ["github"]
        );
        assert_eq!(
            secret_env_upstreams_with(&config, &BTreeSet::new(), |_| false),
            Vec::<String>::new()
        );
        // A process override shadows the file value, so the child keeps running.
        assert_eq!(
            secret_env_upstreams_with(&config, &changed, |key| key == "GITHUB_PAT"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn reverting_a_restart_bound_edit_clears_it() {
        let startup = table("[mcp]\nport = 8765\n");
        assert!(restart_bound_changes(&startup, &startup.clone()).is_empty());
    }
}
