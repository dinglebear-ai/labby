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
//! `[services].built_in_upstream_apis_enabled` apply live. Every other section
//! the daemon reads at startup is named in a warning until Labby restarts.
//!
//! Set `LABBY_CONFIG_WATCH=0` to turn the watcher off; SIGUSR1 and
//! `gateway.reload` keep working.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use labby_gateway::gateway::manager::GatewayManager;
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
    "virtual_servers",
    "quarantined_virtual_servers",
    "gateway",
    // Read on demand or only by CLI commands.
    "config_version",
    "cli",
    "output",
    "setup",
];

/// Keys inside otherwise restart-bound tables that the watcher applies live.
const LIVE_NESTED_KEYS: &[(&str, &str)] = &[
    ("log", "filter"),
    ("services", "built_in_upstream_apis_enabled"),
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
    tokio::spawn(async move {
        // Keep the OS watcher alive for as long as the loop runs.
        let _watcher = watcher;
        run(manager, config_path, env_path, rx, state).await;
    });
}

struct WatchState {
    /// Bytes of both files when they were last handled.
    last_seen: (Option<Vec<u8>>, Option<Vec<u8>>),
    /// The startup file's restart-bound settings, which stay in force until restart.
    startup: toml::Table,
    /// Restart-bound sections reported by the previous change.
    reported: BTreeSet<String>,
}

impl WatchState {
    fn new(config_path: &Path, env_path: &Path) -> Self {
        let config = std::fs::read(config_path).ok();
        let startup = config
            .as_deref()
            .and_then(|raw| std::str::from_utf8(raw).ok())
            .and_then(|raw| raw.parse::<toml::Table>().ok())
            .unwrap_or_default();
        Self {
            last_seen: (config, std::fs::read(env_path).ok()),
            startup,
            reported: BTreeSet::new(),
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
        let config_changed = current.0 != state.last_seen.0;
        state.last_seen = current;
        // Validate the whole file before every reload, including one started
        // by an `.env` save: the gateway reconcile reads only its own slice, so
        // it must never pick up a file that failed validation earlier.
        let config = match validated_config(&config_path) {
            Ok(config) => config,
            Err(error) => {
                tracing::warn!(
                    surface = "cli",
                    action = "config.watch",
                    error = %format!("{error:#}"),
                    "config.toml is invalid; nothing was reloaded and the running config stays in force"
                );
                continue;
            }
        };
        if config_changed {
            apply_host_sections(&config, &mut state);
        }
        reload_gateway(&manager).await;
    }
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

    let enabled = config.services.built_in_upstream_apis_enabled;
    if enabled != crate::registry::runtime_built_in_upstream_apis_enabled() {
        crate::dispatch::setup::refresh_built_in_upstream_registry(enabled);
        tracing::info!(
            surface = "cli",
            action = "config.watch",
            enabled,
            "applied [services].built_in_upstream_apis_enabled from config.toml"
        );
    }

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

async fn reload_gateway(manager: &GatewayManager) {
    match manager.reload_after_file_change(ORIGIN, RELOAD_WAIT).await {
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
    fn reverting_a_restart_bound_edit_clears_it() {
        let startup = table("[mcp]\nport = 8765\n");
        assert!(restart_bound_changes(&startup, &startup.clone()).is_empty());
    }
}
