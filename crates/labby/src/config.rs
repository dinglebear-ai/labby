//! Config loading for the `lab` binary.
//!
//! Order of precedence (highest wins):
//!   1. CLI flags / process environment variables
//!   2. `$LABBY_HOME/.env` (normally `~/.labby/.env`, loaded via `dotenvy`)
//!   3. `$LABBY_HOME/config.toml` (normally `~/.labby/config.toml`)
//!   4. Built-in defaults
//!
//! Service credentials and instance endpoints belong in `.env`. Non-secret
//! operator preferences and defaults (logging, CORS, MCP transport, admin
//! flags) belong in `config.toml`.
//!
//! Multi-instance services follow the `S_<LABEL>_URL` pattern: a service
//! like `unraid` reads `UNRAID_URL` as the default instance and
//! `UNRAID_NODE2_URL` as an additional instance labeled `node2`.

pub mod cli;
pub mod env_merge;
mod env_writer;
pub mod host_write;
#[cfg(test)]
mod host_write_tests;
pub(crate) mod onepassword;
mod paths;
pub(crate) mod secret_files;
pub mod skill_sources;
#[cfg(feature = "gateway")]
pub(crate) mod watch;

pub use env_writer::{EnvCredential, write_env_pairs, write_service_creds};
#[cfg(test)]
use paths::resolve_usage_telemetry_enabled;
pub(crate) use paths::{access_db_path, file_stash_root_path, home_dir};
pub use paths::{
    codemode_journal_db_path, codemode_journal_enabled, config_toml_path, dotenv_path,
    task_routes_db_path, toml_candidates, usage_db_path, usage_telemetry_enabled,
};
pub use secret_files::heal_env_file_permissions;

#[cfg(test)]
use std::sync::atomic::AtomicU8;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::{
    collections::HashMap,
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Write as _,
    num::{NonZeroU32, NonZeroUsize},
    path::{Path, PathBuf},
    time::Duration,
};

// Gateway startup/reload writes this process-wide flag whenever root
// `[code_mode]` changes. In-process peer MCP servers do not hold a
// GatewayManager, but they must still hide raw built-in tools when the root
// server is operating in Code Mode.
static PROCESS_CODE_MODE_ENABLED: AtomicBool = AtomicBool::new(false);
pub const CURRENT_CONFIG_VERSION: u32 = labby_runtime::gateway_config::CONFIG_VERSION;

const fn current_config_version() -> u32 {
    CURRENT_CONFIG_VERSION
}

#[cfg(test)]
static PROCESS_CODE_MODE_TEST_LOCK: Mutex<()> = Mutex::new(());
#[cfg(test)]
static PROCESS_CODE_MODE_TEST_OVERRIDE: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
pub(crate) struct ProcessCodeModeTestGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: bool,
}

#[cfg(test)]
impl Drop for ProcessCodeModeTestGuard {
    fn drop(&mut self) {
        set_process_code_mode_enabled(self.previous);
        PROCESS_CODE_MODE_TEST_OVERRIDE.store(0, Ordering::Release);
    }
}

#[cfg(test)]
pub(crate) fn process_code_mode_test_guard() -> ProcessCodeModeTestGuard {
    let lock = PROCESS_CODE_MODE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = PROCESS_CODE_MODE_ENABLED.load(Ordering::Acquire);
    PROCESS_CODE_MODE_TEST_OVERRIDE.store(u8::from(previous) + 1, Ordering::Release);
    ProcessCodeModeTestGuard {
        _lock: lock,
        previous,
    }
}

pub(crate) fn set_process_code_mode_enabled(enabled: bool) {
    let previous = PROCESS_CODE_MODE_ENABLED.swap(enabled, Ordering::AcqRel);
    if previous != enabled {
        tracing::info!(
            surface = "mcp",
            service = "code_mode",
            action = "code_mode.process_enablement",
            previous_enabled = previous,
            enabled,
            "process-wide code mode enablement changed"
        );
    }
}

#[cfg(test)]
pub(crate) fn set_process_code_mode_enabled_for_test(enabled: bool) {
    set_process_code_mode_enabled(enabled);
    PROCESS_CODE_MODE_TEST_OVERRIDE.store(u8::from(enabled) + 1, Ordering::Release);
}

pub(crate) fn process_code_mode_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = match PROCESS_CODE_MODE_TEST_OVERRIDE.load(Ordering::Acquire) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    } {
        return enabled;
    }
    PROCESS_CODE_MODE_ENABLED.load(Ordering::Acquire)
}

/// Parse a boolean env flag using the standard truthy set
/// (`1` / `true` / `TRUE` / `yes` / `YES`). Absent or any other value is false.
pub(crate) fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name)
        .is_ok_and(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

fn parse_bounded_ms(raw: &str, max: u64) -> Option<u64> {
    raw.parse::<u64>()
        .ok()
        .filter(|value| (1..=max).contains(value))
}

fn parse_bounded_ms_env(name: &str, raw: &str, max: u64) -> Option<u64> {
    let parsed = parse_bounded_ms(raw, max);
    if parsed.is_none() {
        tracing::warn!(
            env_var = name,
            value = raw,
            max_ms = max,
            "ignoring invalid millisecond timeout environment variable; expected 1..=max_ms"
        );
    }
    parsed
}

/// Whether mcp-ui widget -> host tool callbacks are permitted while the Code
/// Mode synthetic surface (`codemode`) is active.
///
/// Default: **off**. When the synthetic surface is on, raw upstream tools are
/// hidden from `list_tools` and normally not callable by name. Setting
/// `LABBY_CODE_MODE_WIDGET_CALLBACKS=1` (or `true`/`yes`) lets a rendered widget's
/// callback reach the upstream proxy by tool name — the tool stays out of
/// `list_tools`, so this only relaxes callability, never visibility. Operators
/// opt in knowingly because it also lets any caller on the session (including
/// the model) invoke a known upstream tool by name.
pub(crate) fn code_mode_widget_callbacks_enabled() -> bool {
    resolved_widget_callbacks_enabled()
}

// ─── Resolved config.toml/env preferences, process-wide ───────────────────
//
// These vars are read from deep call sites (tool dispatch, CLI theming, HTTP
// state construction) that don't have a `&LabConfig` in scope. Rather than
// thread a config reference through every caller, resolve config.toml +
// env-var precedence once at startup and cache the result process-wide,
// mirroring the existing `PROCESS_CODE_MODE_ENABLED` pattern above. Plain
// atomics/mutexes (not `OnceLock`) so tests can freely re-resolve.

static RESOLVED_SHOW_ALL: AtomicBool = AtomicBool::new(false);
static RESOLVED_DEV_MODE: AtomicBool = AtomicBool::new(false);
static RESOLVED_WIDGET_CALLBACKS: AtomicBool = AtomicBool::new(false);
static RESOLVED_INSTALL_ANDROID_SDK: AtomicBool = AtomicBool::new(false);
static RESOLVED_SYMBOLS: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static RESOLVED_PROTECTED_MCP_TIMEOUT_SECS: OnceLock<Mutex<Option<u64>>> = OnceLock::new();
static RESOLVED_CATALOG_NOTIFICATION_TIMEOUT_MS: OnceLock<Mutex<Option<u64>>> = OnceLock::new();
fn resolved_symbols_cell() -> &'static Mutex<Option<String>> {
    RESOLVED_SYMBOLS.get_or_init(|| Mutex::new(None))
}

fn resolved_protected_mcp_timeout_cell() -> &'static Mutex<Option<u64>> {
    RESOLVED_PROTECTED_MCP_TIMEOUT_SECS.get_or_init(|| Mutex::new(None))
}

fn resolved_catalog_notification_timeout_cell() -> &'static Mutex<Option<u64>> {
    RESOLVED_CATALOG_NOTIFICATION_TIMEOUT_MS.get_or_init(|| Mutex::new(None))
}

/// Resolve config.toml + env-var precedence for the small set of
/// preferences read from call sites without direct config access, and cache
/// the result process-wide. Call once after `config.toml` and the canonical
/// `.env` load but before dispatch — see `entrypoint.rs`.
pub(crate) fn install_resolved_preferences(config: &LabConfig) {
    RESOLVED_SHOW_ALL.store(
        env_flag_enabled("LABBY_SHOW_ALL") || config.mcp.show_all.unwrap_or(false),
        Ordering::Release,
    );
    RESOLVED_DEV_MODE.store(
        std::env::var("LABBY_DEV_MODE").as_deref() == Ok("1")
            || config.api.dev_mode.unwrap_or(false),
        Ordering::Release,
    );
    RESOLVED_WIDGET_CALLBACKS.store(
        env_flag_enabled("LABBY_CODE_MODE_WIDGET_CALLBACKS")
            || config.code_mode.widget_callbacks.unwrap_or(false),
        Ordering::Release,
    );
    RESOLVED_INSTALL_ANDROID_SDK.store(
        env_flag_enabled("LABBY_ENABLE_ANDROID_SDK")
            || config.setup.install_android_sdk.unwrap_or(false),
        Ordering::Release,
    );
    let symbols = std::env::var("LABBY_SYMBOLS")
        .ok()
        .or_else(|| config.output.symbols.clone());
    *resolved_symbols_cell()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = symbols;
    let protected_mcp_timeout_secs = std::env::var("LABBY_PROTECTED_MCP_CONNECT_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .or(config.api.protected_mcp_connect_timeout_secs);
    *resolved_protected_mcp_timeout_cell()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = protected_mcp_timeout_secs;
    let catalog_notification_timeout_ms =
        std::env::var("LABBY_MCP_CATALOG_NOTIFICATION_TIMEOUT_MS")
            .ok()
            .and_then(|raw| {
                parse_bounded_ms_env(
                    "LABBY_MCP_CATALOG_NOTIFICATION_TIMEOUT_MS",
                    &raw,
                    MAX_CATALOG_NOTIFICATION_TIMEOUT_MS,
                )
            })
            .or(config.mcp.catalog_notification_timeout_ms);
    *resolved_catalog_notification_timeout_cell()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = catalog_notification_timeout_ms;
}

pub(crate) fn resolved_show_all() -> bool {
    RESOLVED_SHOW_ALL.load(Ordering::Acquire)
}

pub(crate) fn resolved_dev_mode() -> bool {
    RESOLVED_DEV_MODE.load(Ordering::Acquire)
}

pub(crate) fn resolved_widget_callbacks_enabled() -> bool {
    RESOLVED_WIDGET_CALLBACKS.load(Ordering::Acquire)
}

/// Resolved "install android-sdk during provision" flag, folding
/// `LABBY_ENABLE_ANDROID_SDK=1` env over `[setup].install_android_sdk` config.
/// Read by the provision plan builder (`ActionKind::AndroidSdk`).
pub(crate) fn resolved_install_android_sdk() -> bool {
    RESOLVED_INSTALL_ANDROID_SDK.load(Ordering::Acquire)
}

pub(crate) fn resolved_symbols() -> Option<String> {
    resolved_symbols_cell()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

pub(crate) fn resolved_protected_mcp_connect_timeout_secs() -> Option<u64> {
    *resolved_protected_mcp_timeout_cell()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn resolved_catalog_notification_timeout() -> Duration {
    Duration::from_millis(
        resolved_catalog_notification_timeout_cell()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or(DEFAULT_CATALOG_NOTIFICATION_TIMEOUT_MS),
    )
}

use anyhow::{Context, Result};
use labby_auth::config as auth_config;
use labby_runtime::config_backup::{
    CONFIG_BACKUP_MAX_AGE, CONFIG_BACKUP_MAX_BYTES, CONFIG_BACKUP_RETENTION, ConfigBackupCandidate,
    ConfigBackupRetention, create_config_backup, prune_config_backups,
    select_config_backups_to_prune,
};
use serde::{Deserialize, Serialize, Serializer};

pub const WEB_UI_AUTH_DISABLED_ENV: &str = "LABBY_WEB_UI_AUTH_DISABLED";
pub const WEB_UI_AUTH_DISABLED_LEGACY_ENV: &str = "LABBY_WEB_UI_DISABLE_AUTH";
const DEFAULT_UPSTREAM_REQUEST_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_CATALOG_NOTIFICATION_TIMEOUT_MS: u64 = 5_000;
const MAX_CATALOG_NOTIFICATION_TIMEOUT_MS: u64 = 60_000;
/// Default deadline for a *relayed* upstream tool call (see
/// [`LabConfig::upstream_relay_timeout`]).
///
/// Relayed calls carry a human-in-the-loop round trip — the upstream raises an
/// `elicitation/create` that is forwarded to the downstream agent and answered
/// by a person — so the ordinary 30s `upstream_request_timeout` would abort
/// legitimate confirmations. The relay deadline defaults to 5 minutes to give a
/// human time to respond while still bounding the dedicated connection's
/// lifetime. Only the relay path uses this; the pooled hot path keeps
/// [`DEFAULT_UPSTREAM_REQUEST_TIMEOUT_MS`].
const DEFAULT_UPSTREAM_RELAY_TIMEOUT_MS: u64 = 300_000;
/// Headroom added to the longest configured upstream deadline when deriving the
/// hosted HTTP transport timeout (see [`LabConfig::http_request_timeout`]).
///
/// Covers the work bracketing the upstream call itself — auth, Code Mode
/// compilation, connection-pool checkout, response serialization — so the inner
/// deadline is always the one that fires on a slow upstream.
const HTTP_REQUEST_TIMEOUT_MARGIN: Duration = Duration::from_secs(30);
#[cfg(test)]
static TEST_CONFIG_TOML_PATH: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

#[cfg(test)]
pub(crate) fn set_test_config_toml_path(path: Option<PathBuf>) {
    let slot = TEST_CONFIG_TOML_PATH.get_or_init(|| Mutex::new(None));
    *slot.lock().expect("test config path lock") = path;
}

/// Fully-resolved `lab` configuration, assembled from env + TOML.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabConfig {
    /// Persisted configuration schema version. Missing legacy values migrate to v1.
    #[serde(default = "current_config_version")]
    pub config_version: u32,
    /// Retired; see [`RetiredDepotTable`].
    #[serde(default)]
    pub depot: RetiredDepotTable,
    /// Default output format for CLI commands that print tables.
    #[serde(default)]
    pub output: OutputPreferences,
    /// Non-secret operator CLI destinations, in the existing host configuration.
    #[serde(default)]
    pub cli: cli::CliPreferences,
    /// Selected only by a CLI invocation; never persisted or applied to the daemon.
    #[serde(skip)]
    pub cli_target: Option<cli::SelectedTarget>,
    /// MCP server defaults.
    #[serde(default)]
    pub mcp: McpPreferences,
    /// Ephemeral stdio MCP proxy defaults.
    #[serde(default)]
    pub proxy: crate::proxy::config::ProxyPreferences,
    /// Logging preferences (overridden by `LABBY_LOG` / `LABBY_LOG_FORMAT` env vars).
    #[serde(default)]
    pub log: LogPreferences,
    /// Local Labby server-log subsystem preferences.
    #[serde(default)]
    pub local_logs: Option<LocalLogsPreferences>,
    /// HTTP API preferences.
    #[serde(default)]
    pub api: ApiPreferences,
    /// Web UI preferences.
    #[serde(default)]
    pub web: WebPreferences,
    /// Principal-scoped durable File Stash storage.
    #[serde(default)]
    pub file_stash: FileStashPreferences,
    /// OAuth callback relay preferences.
    #[serde(default)]
    pub oauth: OauthPreferences,
    /// Admin tool settings.
    #[serde(default)]
    pub admin: AdminPreferences,
    /// Per-service preference overrides.
    #[serde(default)]
    pub services: ServicePreferences,
    /// Setup/provision preferences (operator toggles for `labby setup --provision`).
    #[serde(default)]
    pub setup: SetupPreferences,
    /// HTTP auth mode preferences.
    #[serde(default)]
    pub auth: Option<AuthFileConfig>,
    /// Gateway-wide Code Mode exposure and execution settings.
    #[serde(default)]
    pub code_mode: CodeModeConfig,
    /// The ACP adapters the agent host starts.
    #[serde(default)]
    pub agent_host: AgentHostPreferences,
    /// Visibility of Labby-owned MCP App surfaces other than Code Mode.
    #[serde(default)]
    pub mcp_apps: McpAppsConfig,
    /// Optional server-held exact-revision Skill acquisition connections.
    #[serde(default)]
    pub artifacts: ArtifactPreferences,
    /// Git repositories whose skills are served and kept in sync.
    #[serde(
        default,
        skip_serializing_if = "skill_sources::SkillsPreferences::is_empty"
    )]
    pub skills: skill_sources::SkillsPreferences,
    /// Maximum time to wait for one proxied upstream MCP tool/resource/prompt response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_request_timeout_ms: Option<u64>,
    /// Maximum time to wait for one proxied MRTR-capable upstream tool call.
    /// This path preserves `input_required` responses for the downstream
    /// client and gets its own longer deadline (default 5 minutes; see
    /// [`LabConfig::upstream_relay_timeout`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_relay_timeout_ms: Option<u64>,
    /// Upstream MCP servers to proxy through the gateway.
    #[serde(default)]
    pub upstream: Vec<UpstreamConfig>,
    /// Imported upstreams removed by an operator. Auto-import honors this list
    /// so deleted external-config entries do not immediately return on restart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upstream_import_tombstones: Vec<UpstreamImportTombstone>,
    /// Discovered upstreams waiting for operator approval. Populated when
    /// `gateway_import_mode = "pending"`. Empty when mode is `"off"` or `"auto"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upstream_pending: Vec<UpstreamConfig>,
    /// Controls how external MCP config discovery behaves on startup.
    /// - `"off"` (default): discovery is disabled; no auto-import.
    /// - `"pending"`: discover on startup, queue for approval — never auto-apply.
    /// - `"auto"`: auto-import everything not tombstoned (legacy behavior).
    #[serde(default)]
    pub gateway_import_mode: GatewayImportMode,
    /// Named reusable gateway capability projections.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loadouts: Vec<GatewayLoadoutConfig>,
    /// Public HTTP MCP routes protected by Lab OAuth and proxied by Lab.
    ///
    /// These are intentionally separate from `upstream`: upstreams import tools
    /// into Lab, while protected MCP routes expose a backend MCP server through
    /// Lab as an OAuth resource server.
    #[serde(default)]
    pub protected_mcp_routes: Vec<ProtectedMcpRouteConfig>,
    /// Canonical public URL model for the app and MCP gateway.
    ///
    /// Use [`LabConfig::public_urls()`] to read resolved values with env-var
    /// precedence rather than accessing this field directly.
    #[serde(default)]
    pub public_urls: Option<PublicUrlsConfig>,
    /// Gateway spawn-guard and command-allowlist preferences.
    #[serde(default)]
    pub gateway: GatewayPreferences,
    /// Code Mode `openapi` local-provider spec configuration.
    ///
    /// Non-secret only (spec URL/path, label, mandatory base_url, allowlist);
    /// credentials are read from `OPENAPI_<LABEL>_*` env vars, never TOML.
    #[serde(default)]
    pub openapi: OpenApiTomlSection,
}

impl Default for LabConfig {
    fn default() -> Self {
        toml::from_str("").expect("the empty built-in LabConfig must deserialize")
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactPreferences {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ArtifactSourceConfig>,
    /// Exact private addresses a source endpoint may be pinned to, by host.
    /// `None` means the table is absent; an empty table grants nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_hosts: Option<BTreeMap<String, BTreeSet<std::net::IpAddr>>>,
}

/// Most exact addresses one Artifact source or private-host grant may list.
pub(crate) const MAX_ARTIFACT_PINNED_ADDRESSES: usize = 32;
const MAX_ARTIFACT_PRIVATE_HOSTS: usize = 16;

impl LabConfig {
    /// Private-address grants from `[artifacts.private_hosts]`, or from the
    /// retired `[depot.private_hosts]` table when the new one is absent. An
    /// empty new table revokes every grant.
    pub(crate) fn artifact_private_hosts(
        &self,
    ) -> std::result::Result<&BTreeMap<String, BTreeSet<std::net::IpAddr>>, &'static str> {
        let hosts = self
            .artifacts
            .private_hosts
            .as_ref()
            .unwrap_or(&self.depot.private_hosts);
        if hosts.len() > MAX_ARTIFACT_PRIVATE_HOSTS
            || hosts.iter().any(|(host, addresses)| {
                host.is_empty()
                    || host.len() > 253
                    || addresses.is_empty()
                    || addresses.len() > MAX_ARTIFACT_PINNED_ADDRESSES
            })
        {
            return Err("invalid Artifact private host policy");
        }
        Ok(hosts)
    }
}

/// Leftover `[depot]` table from releases with a built-in Depot client.
///
/// Every key is ignored except `private_hosts`, which repository sources used
/// for their private-address grants before `[artifacts.private_hosts]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RetiredDepotTable {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub private_hosts: BTreeMap<String, BTreeSet<std::net::IpAddr>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactSourceConfig {
    pub id: String,
    pub kind: ArtifactSourceKind,
    /// Exact-revision acquisition endpoint used by `artifacts.import`.
    pub endpoint: String,
    /// Retired with Depot sources; accepted so existing files load, never used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_plane_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_addresses: Vec<std::net::IpAddr>,
    /// Name of an environment variable containing the server-held bearer secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token_env: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactSourceKind {
    /// Retired: parsed so existing files load, then reported and disabled.
    Depot,
    Repository,
}

/// `[openapi]` config section: a list of `[[openapi.specs]]` tables.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenApiTomlSection {
    /// Configured specs.
    #[serde(default)]
    pub specs: Vec<OpenApiSpecToml>,
}

/// One `[[openapi.specs]]` table. Non-secret fields only.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenApiSpecToml {
    /// Provider label (`openapi::<label>.<operationId>`).
    #[serde(default)]
    pub label: String,
    /// Mandatory base URL for outbound requests (validated at load time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Spec document URL (mutually exclusive with `spec_path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_url: Option<String>,
    /// Spec document filesystem path (mutually exclusive with `spec_url`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_path: Option<String>,
    /// Header name for `OPENAPI_<LABEL>_API_KEY` injection (default `X-API-Key`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_header: Option<String>,
    /// OAuth-enabled gateway upstream used to resolve a bearer token for the
    /// authenticated caller subject at dispatch time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_upstream: Option<String>,
    /// Deny-by-default allowlist of raw operationIds.
    #[serde(default)]
    pub allowed_operations: Vec<String>,
}

// `GatewayPreferences` moved to `labby_runtime::gateway_config`; re-exported above.

impl LabConfig {
    /// Resolve the canonical public URL pair after env-over-config merge.
    ///
    /// Precedence (highest wins):
    ///   1. `LABBY_PUBLIC_URL` env var (app), `LABBY_MCP_GATEWAY_URL` env var (gateway)
    ///   2. `config.toml` `[public_urls]` section
    ///   3. Legacy `[auth].public_url` field (app only, for backward compat)
    pub fn public_urls(&self) -> ResolvedPublicUrls {
        // Env wins
        let env_app = std::env::var("LABBY_PUBLIC_URL")
            .ok()
            .filter(|v| !v.is_empty());
        let env_gw = std::env::var("LABBY_MCP_GATEWAY_URL")
            .ok()
            .filter(|v| !v.is_empty());

        let app = env_app
            .or_else(|| self.public_urls.as_ref().and_then(|p| p.app.clone()))
            .or_else(|| {
                // Backward compat: fall back to [auth].public_url
                self.auth.as_ref().and_then(|a| a.public_url.clone())
            });

        let mcp_gateway = env_gw.or_else(|| {
            self.public_urls
                .as_ref()
                .and_then(|p| p.mcp_gateway.clone())
        });

        ResolvedPublicUrls { app, mcp_gateway }
    }

    /// Project the gateway-relevant slice of this config into the surface-neutral
    /// [`GatewayConfig`] DTO the `GatewayManager` owns in memory.
    #[must_use]
    pub fn to_gateway_config(&self) -> GatewayConfig {
        GatewayConfig {
            code_mode: self.code_mode.clone(),
            mcp_apps: self.mcp_apps,
            upstream_request_timeout_ms: self.upstream_request_timeout_ms,
            upstream_relay_timeout_ms: self.upstream_relay_timeout_ms,
            upstream: self.upstream.clone(),
            upstream_import_tombstones: self.upstream_import_tombstones.clone(),
            upstream_pending: self.upstream_pending.clone(),
            loadouts: self.loadouts.clone(),
            protected_mcp_routes: self.protected_mcp_routes.clone(),
            gateway: self.gateway.clone(),
        }
    }

    /// Overwrite the gateway-owned sections of this config from `gw`, leaving
    /// every non-gateway section (and any foreign top-level keys preserved by
    /// the toml_edit render path) untouched.
    pub fn apply_gateway_config(&mut self, gw: &GatewayConfig) {
        self.code_mode = gw.code_mode.clone();
        self.mcp_apps = gw.mcp_apps;
        self.upstream_request_timeout_ms = gw.upstream_request_timeout_ms;
        self.upstream_relay_timeout_ms = gw.upstream_relay_timeout_ms;
        self.upstream = gw.upstream.clone();
        self.upstream_import_tombstones = gw.upstream_import_tombstones.clone();
        self.upstream_pending = gw.upstream_pending.clone();
        self.loadouts = gw.loadouts.clone();
        self.protected_mcp_routes = gw.protected_mcp_routes.clone();
        self.gateway = gw.gateway.clone();
    }
}

impl From<&LabConfig> for GatewayConfig {
    fn from(cfg: &LabConfig) -> Self {
        cfg.to_gateway_config()
    }
}

impl LabConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        check_config_version(self.config_version)?;
        self.code_mode.validate()?;
        self.skills
            .validate()
            .map_err(|reason| ConfigError::InvalidSection {
                section: "skills",
                reason,
            })?;
        self.file_stash.validate()?;
        self.proxy
            .validate()
            .map_err(|error| ConfigError::InvalidProxyConfig {
                reason: error.to_string(),
            })?;
        // Shared with every gateway reload, so SIGUSR1 and `gateway.reload`
        // hold these to the same bounds as startup.
        labby_runtime::gateway_config::validate_upstream_timeouts(
            self.upstream_request_timeout_ms,
            self.upstream_relay_timeout_ms,
        )?;
        if let Some(value) = self.mcp.catalog_notification_timeout_ms
            && !(1..=MAX_CATALOG_NOTIFICATION_TIMEOUT_MS).contains(&value)
        {
            return Err(ConfigError::InvalidCatalogNotificationTimeout { value });
        }
        for upstream in &self.upstream {
            upstream.validate()?;
        }
        validate_protected_mcp_routes_for_startup(self)?;
        Ok(())
    }

    pub fn upstream_request_timeout(&self) -> Duration {
        Duration::from_millis(
            self.upstream_request_timeout_ms
                .unwrap_or(DEFAULT_UPSTREAM_REQUEST_TIMEOUT_MS),
        )
    }

    /// Deadline for a single *relayed* upstream tool call.
    ///
    /// Distinct from [`Self::upstream_request_timeout`] because the relay path
    /// blocks on a human answering an elicitation forwarded from the upstream;
    /// reusing the 30s request timeout would abort real confirmations. Defaults
    /// to `DEFAULT_UPSTREAM_RELAY_TIMEOUT_MS` (5 minutes) when unset.
    pub fn upstream_relay_timeout(&self) -> Duration {
        Duration::from_millis(
            self.upstream_relay_timeout_ms
                .unwrap_or(DEFAULT_UPSTREAM_RELAY_TIMEOUT_MS),
        )
    }

    /// Transport-level deadline for one hosted HTTP request.
    ///
    /// This is a backstop for requests that outlive every inner deadline, not a
    /// product timeout. It is derived from the configured upstream deadlines so
    /// it can never fire *before* the timeout it is supposed to wrap: a request
    /// that exceeds `upstream_request_timeout` / `upstream_relay_timeout` must
    /// fail with a structured MCP error from the dispatch layer, not a bare 504
    /// from the HTTP stack.
    ///
    /// A fixed cap here previously overrode both settings — an operator raising
    /// `upstream_request_timeout_ms` past 30s got no effect, because the
    /// transport killed the response first and discarded a tool call that had
    /// already succeeded.
    ///
    /// One more inner deadline rides on a single hosted request and is covered
    /// the same way: a Code Mode run (`code_mode.timeout_ms`, carried by the
    /// `/mcp` request that started it).
    pub fn http_request_timeout(&self) -> Duration {
        self.upstream_request_timeout()
            .max(self.upstream_relay_timeout())
            .max(Duration::from_millis(self.code_mode.timeout_ms))
            .saturating_add(HTTP_REQUEST_TIMEOUT_MARGIN)
    }

    pub fn normalize_protected_mcp_routes(&mut self) -> Result<(), ConfigError> {
        for route in &mut self.protected_mcp_routes {
            if let Some(host) =
                labby_runtime::gateway_config::normalize_public_host_port(&route.public_host)
            {
                route.public_host = host;
            }
            route.upstream = route
                .upstream
                .take()
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty());
            if let Some(ProtectedMcpRouteTarget::GatewaySubset(target)) = &mut route.target {
                if let Some(project_id) = target.project_id.take() {
                    let project_id = project_id.trim().to_string();
                    if !labby_runtime::gateway_config::is_canonical_project_id(&project_id) {
                        return Err(ConfigError::InvalidProtectedRoute {
                            name: route.name.clone(),
                            field: "target.project_id",
                            value: "project binding must not be empty".to_string(),
                        });
                    }
                    target.project_id = Some(project_id);
                }
                target.loadout = target
                    .loadout
                    .take()
                    .map(|name| name.trim().to_string())
                    .filter(|name| !name.is_empty());
                normalize_string_list(&mut target.upstreams, "target.upstreams").map_err(
                    |field| ConfigError::InvalidProtectedRoute {
                        name: route.name.clone(),
                        field,
                        value: "gateway_subset target entries must not be empty".to_string(),
                    },
                )?;
                normalize_string_list(&mut target.services, "target.services").map_err(
                    |field| ConfigError::InvalidProtectedRoute {
                        name: route.name.clone(),
                        field,
                        value: "gateway_subset target entries must not be empty".to_string(),
                    },
                )?;
                // Mirrors the identical guard in
                // `labby_runtime::gateway_config::GatewayConfig::normalize_protected_mcp_routes`.
                // THIS is the copy `load_toml` runs, and therefore the copy the
                // mounted route scopes in `cli/serve.rs` are built from — the
                // runtime copy alone left the guard off the serve path
                // (review finding on lab-eyeuv). Keep the two in sync.
                if let Some(reserved) = target
                    .upstreams
                    .iter()
                    .find(|name| name.starts_with(IN_PROCESS_UPSTREAM_PREFIX))
                {
                    return Err(ConfigError::InvalidProtectedRoute {
                        name: route.name.clone(),
                        field: "target.upstreams",
                        value: format!(
                            "`{reserved}` uses the reserved `{IN_PROCESS_UPSTREAM_PREFIX}` \
                             prefix; built-in service peers cannot be routed to a protected \
                             subset — list the service under `target.services` instead"
                        ),
                    });
                }
            }
            if route.target.is_some()
                && (route.upstream.is_some() || !route.backend_url.trim().is_empty())
            {
                return Err(ConfigError::InvalidProtectedRoute {
                    name: route.name.clone(),
                    field: "target",
                    value:
                        "protected MCP route target cannot be combined with upstream or backend_url"
                            .to_string(),
                });
            }
            if route.target.is_some() {
                route.backend_url = String::new();
                route.backend_mcp_path = default_mcp_path();
                continue;
            }
            if route.upstream.is_some() && route.backend_url.trim().is_empty() {
                route.backend_url = String::new();
            } else {
                route.backend_url =
                    normalize_protected_backend_url(&route.backend_url, &route.backend_mcp_path)
                        .map_err(|_| ConfigError::InvalidProtectedRoute {
                            name: route.name.clone(),
                            field: "backend_url",
                            value: labby_runtime::redact::redact_refused_url(&route.backend_url),
                        })?;
            }
            route.backend_mcp_path = default_mcp_path();
        }
        Ok(())
    }
}

fn normalize_string_list(
    values: &mut Vec<String>,
    field: &'static str,
) -> Result<(), &'static str> {
    let mut normalized = Vec::new();
    for value in std::mem::take(values) {
        let name = value.trim().to_string();
        if name.is_empty() {
            return Err(field);
        }
        if !normalized.contains(&name) {
            normalized.push(name);
        }
    }
    *values = normalized;
    Ok(())
}

fn validate_protected_mcp_routes_for_startup(cfg: &LabConfig) -> Result<(), ConfigError> {
    let mut names = std::collections::HashSet::new();
    let mut enabled_keys = std::collections::HashSet::new();
    let upstream_names: std::collections::HashSet<&str> = cfg
        .upstream
        .iter()
        .map(|upstream| upstream.name.as_str())
        .collect();
    let registry = crate::registry::build_docs_registry();
    let service_names: std::collections::HashSet<&str> = registry
        .services()
        .iter()
        .filter(|service| registry.supports_context_free_dispatch(service.name))
        .map(|service| service.name)
        .collect();
    let loadout_names: std::collections::HashSet<&str> = cfg
        .loadouts
        .iter()
        .map(|loadout| loadout.name.as_str())
        .collect();

    for route in &cfg.protected_mcp_routes {
        validate_protected_mcp_route_for_startup(
            route,
            &upstream_names,
            &service_names,
            &loadout_names,
        )?;
        if !names.insert(route.name.trim().to_string()) {
            return Err(ConfigError::InvalidProtectedRoute {
                name: route.name.clone(),
                field: "name",
                value: format!(
                    "protected MCP route `{}` appears more than once",
                    route.name
                ),
            });
        }
        if route.enabled {
            let key = (
                route.public_host.trim().to_ascii_lowercase(),
                route.public_path.trim().to_string(),
            );
            if !enabled_keys.insert(key) {
                return Err(ConfigError::InvalidProtectedRoute {
                    name: route.name.clone(),
                    field: "public_path",
                    value: format!(
                        "duplicate enabled protected MCP route for {}{}",
                        route.public_host, route.public_path
                    ),
                });
            }
        }
    }
    Ok(())
}

fn validate_protected_mcp_route_for_startup(
    route: &ProtectedMcpRouteConfig,
    upstream_names: &std::collections::HashSet<&str>,
    service_names: &std::collections::HashSet<&str>,
    loadout_names: &std::collections::HashSet<&str>,
) -> Result<(), ConfigError> {
    if route.name.trim().is_empty() {
        return invalid_protected_route(
            route,
            "name",
            "protected MCP route name must not be empty",
        );
    }
    validate_protected_public_path_for_startup(route, route.public_path.trim())?;
    if route.target.is_some() && (route.upstream.is_some() || !route.backend_url.trim().is_empty())
    {
        return invalid_protected_route(
            route,
            "target",
            "protected MCP route target cannot be combined with upstream or backend_url",
        );
    }

    if let Some(ProtectedMcpRouteTarget::GatewaySubset(target)) = &route.target {
        if target.loadout.is_some()
            && (!target.upstreams.is_empty()
                || !target.services.is_empty()
                || target.expose_code_mode)
        {
            return invalid_protected_route(
                route,
                "target.loadout",
                "gateway_subset target with `loadout` cannot also set inline upstreams, services, or expose_code_mode",
            );
        }
        if target.loadout.is_none()
            && target.upstreams.is_empty()
            && target.services.is_empty()
            && !target.expose_code_mode
        {
            return invalid_protected_route(
                route,
                "target",
                "gateway_subset target must set a loadout or expose at least one upstream, service, or Code Mode",
            );
        }
        if let Some(loadout) = target.loadout.as_deref()
            && !loadout_names.contains(loadout)
        {
            return invalid_protected_route(
                route,
                "target.loadout",
                format!("unknown gateway_subset loadout `{loadout}`"),
            );
        }
        if route.enabled {
            for upstream in &target.upstreams {
                if !upstream_names.contains(upstream.as_str()) {
                    return invalid_protected_route(
                        route,
                        "target.upstreams",
                        format!("unknown gateway_subset upstream `{upstream}`"),
                    );
                }
            }
            for service in &target.services {
                if !service_names.contains(service.as_str())
                    && service != SKILLS_ROUTE_SERVICE
                    && !RETIRED_SERVICES.contains(&service.as_str())
                {
                    return invalid_protected_route(
                        route,
                        "target.services",
                        format!("unknown gateway_subset service `{service}`"),
                    );
                }
            }
        }
        return Ok(());
    }

    match (
        route.upstream.as_deref(),
        route.backend_url.trim().is_empty(),
    ) {
        (Some(_), true) | (None, false) => Ok(()),
        (Some(_), false) => invalid_protected_route(
            route,
            "upstream",
            "protected MCP route must set either upstream or backend_url, not both",
        ),
        (None, true) => invalid_protected_route(
            route,
            "backend_url",
            "protected MCP route must set upstream or backend_url",
        ),
    }
}

fn validate_protected_public_path_for_startup(
    route: &ProtectedMcpRouteConfig,
    path: &str,
) -> Result<(), ConfigError> {
    if path == "/" {
        return invalid_protected_route(
            route,
            "public_path",
            "public_path must include a service segment",
        );
    }
    let lower = path.to_ascii_lowercase();
    if lower.starts_with("/.well-known")
        || lower.starts_with("/v1")
        || crate::oauth::public_relay::is_reserved_public_relay_path(path)
    {
        return invalid_protected_route(
            route,
            "public_path",
            "public_path conflicts with Lab reserved routes",
        );
    }
    if lower.contains("%2f")
        || lower.contains("%5c")
        || lower.contains("%2e")
        || path.contains('\\')
        || path
            .split('/')
            .any(|segment| segment == "." || segment == "..")
        || path.contains("//")
    {
        return invalid_protected_route(
            route,
            "public_path",
            "public_path contains unsafe or ambiguous path segments",
        );
    }
    Ok(())
}

fn invalid_protected_route(
    route: &ProtectedMcpRouteConfig,
    field: &'static str,
    value: impl Into<String>,
) -> Result<(), ConfigError> {
    Err(ConfigError::InvalidProtectedRoute {
        name: route.name.clone(),
        field,
        value: value.into(),
    })
}

// Gateway config DTOs and their dependency closure now live in
// `labby_runtime::gateway_config`. They are re-exported below so the rest of
// this module and all external callers keep their existing import paths.
// Serde shape (defaults, renames, skip rules) is preserved exactly there.
// Some entries are only referenced from tests after the gateway runtime moved to
// `labby-gateway`; keep them as the public `labby::config` surface and silence the
// bin-target unused-import lint.
#[allow(unused_imports)]
pub use labby_runtime::gateway_config::IN_PROCESS_UPSTREAM_PREFIX;
pub use labby_runtime::gateway_config::{
    CodeModeConfig, CodeModeResultShapePolicy, ConfigError, GatewayConfig, GatewayImportMode,
    GatewayLoadoutConfig, GatewayPreferences, ImportSource, McpAppsConfig,
    ProtectedGatewaySubsetTarget, ProtectedMcpRouteConfig, ProtectedMcpRouteEffectiveTarget,
    ProtectedMcpRouteTarget, ResolvedPublicUrls, UpstreamConfig, UpstreamImportTombstone,
    UpstreamOauthConfig, UpstreamOauthCredentialSource, UpstreamOauthMode,
    UpstreamOauthRegistration, WebPreferences, default_mcp_path, default_true,
    normalize_protected_backend_url,
};
// Re-exported for the public `labby::config` API surface (consumed by the
// `upstream_oauth` integration test); not referenced within the binary build,
// so silence the bin-target unused-import lint.
#[allow(unused_imports)]
pub use labby_runtime::gateway_config::canonicalize_upstream_url;

/// Table/json formatting defaults.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputPreferences {
    /// Default format: `human` or `json`. Honored unless `--json` overrides.
    #[serde(default)]
    pub format: Option<String>,
    /// Symbol set for CLI output: `"unicode"` (default) or `"ascii"`.
    /// Overridden by `LABBY_SYMBOLS` env var.
    #[serde(default)]
    pub symbols: Option<String>,
}

/// MCP server defaults.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpPreferences {
    /// Default transport (`stdio`, `http`, or `unix_socket`).
    #[serde(default)]
    pub transport: Option<String>,
    /// Default bind address for the HTTP transport.
    #[serde(default)]
    pub host: Option<String>,
    /// Default port for the HTTP transport.
    #[serde(default)]
    pub port: Option<u16>,
    /// Filesystem Unix-domain socket path, or Linux abstract `@name` notation,
    /// used when `transport = "unix_socket"`.
    #[serde(default)]
    pub socket_path: Option<PathBuf>,
    /// Filesystem socket mode in octal, such as `0660` or `0o660`.
    #[serde(default)]
    pub socket_mode: Option<String>,
    /// Optional owner UID applied after binding a filesystem socket.
    #[serde(default)]
    pub socket_uid: Option<u32>,
    /// Optional owner GID applied after binding a filesystem socket.
    #[serde(default)]
    pub socket_gid: Option<u32>,
    /// Optional kernel peer UID allowlist for Unix-socket authorization.
    #[serde(default)]
    pub peer_uid: Option<u32>,
    /// Optional kernel peer GID allowlist for Unix-socket authorization.
    #[serde(default)]
    pub peer_gid: Option<u32>,
    /// Additional allowed hosts for DNS rebinding protection.
    #[serde(default)]
    pub allowed_hosts: Option<Vec<String>>,
    /// Show the full service catalog regardless of env-var presence.
    /// Overridden by `LABBY_SHOW_ALL` env var.
    #[serde(default)]
    pub show_all: Option<bool>,
    /// Maximum time to wait for one MCP peer catalog-change notification.
    /// Overridden by `LABBY_MCP_CATALOG_NOTIFICATION_TIMEOUT_MS`.
    #[serde(default)]
    pub catalog_notification_timeout_ms: Option<u64>,
    /// MCP files extension (`io.modelcontextprotocol/files`) relay settings.
    #[serde(default)]
    pub files: Option<McpFilesPreferences>,
}

/// When Labby carries file bytes for its callers instead of handing them an
/// upstream's own target. See `docs/surfaces/MCP.md#files-extension-sep-3635`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesRelayMode {
    /// Never relay. Targets a caller cannot use on its own (`path` targets
    /// and `credentials: "include"`) are refused: for an upload the tool does
    /// not run, and a returned file is left out of the result with a note.
    Off,
    /// Relay only the targets a caller cannot use on its own; presigned
    /// `url` targets pass through unchanged.
    #[default]
    PathIncludeOnly,
    /// Relay every target, so callers only ever reach Labby.
    All,
}

/// `[mcp.files]`: relay mode and size limits for the MCP files extension.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpFilesPreferences {
    /// `off`, `path_include_only` (default) or `all`.
    #[serde(default)]
    pub relay: Option<FilesRelayMode>,
    /// Largest file Labby relays, in bytes. Default 256 MiB.
    #[serde(default)]
    pub max_file_bytes: Option<u64>,
    /// Largest total of relayed files in one tool call, in bytes.
    /// Default 1 GiB.
    #[serde(default)]
    pub max_call_bytes: Option<u64>,
    /// Operator allowlist for test rigs: let relayed `url` targets use `http`
    /// and addresses that are not globally reachable. Default `false`.
    #[serde(default)]
    pub allow_private_url_targets: Option<bool>,
}

/// Canonical public URL model.
///
/// `app` is the Lab UI and OAuth issuer, e.g. `https://lab.example.com`.
/// `mcp_gateway` is the MCP endpoint base URL when hosted on a separate hostname,
/// e.g. `https://mcp.example.com`.  When absent the gateway is assumed to be
/// reachable at the app URL.
///
/// Values are read from config.toml; env vars `LABBY_PUBLIC_URL` (app) and
/// `LABBY_MCP_GATEWAY_URL` (mcp_gateway) take precedence and may be set in
/// `~/.labby/.env`.
///
/// Accessor: [`LabConfig::public_urls()`] returns a resolved [`ResolvedPublicUrls`].
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct PublicUrlsConfig {
    /// Public app (UI + OAuth) base URL, e.g. `https://lab.example.com`.
    #[serde(default)]
    pub app: Option<String>,
    /// Separate MCP gateway base URL, e.g. `https://mcp.example.com`.
    /// Leave blank when the app and MCP gateway share the same hostname.
    #[serde(default)]
    pub mcp_gateway: Option<String>,
}

// `ResolvedPublicUrls` moved to `labby_runtime::gateway_config`; re-exported above.

/// File-backed auth preferences merged with environment variables at startup.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthFileConfig {
    /// `bearer` preserves LABBY_MCP_HTTP_TOKEN; `oauth` enables the internal auth server.
    #[serde(default)]
    pub mode: Option<String>,
    /// Public URL used for metadata and Google callback construction.
    #[serde(default)]
    pub public_url: Option<String>,
    /// Optional path override for the SQLite auth store.
    #[serde(default)]
    pub sqlite_path: Option<PathBuf>,
    /// Optional path override for the persisted JWT signing key.
    #[serde(default)]
    pub key_path: Option<PathBuf>,
    /// Enable dynamic client registration (default true). CIMD remains available.
    #[serde(default)]
    pub enable_dynamic_registration: Option<bool>,
    /// Legacy bootstrap secret retained for configuration compatibility.
    #[serde(default)]
    pub bootstrap_secret: Option<String>,
    /// Additional redirect URI patterns allowed for dynamic client registration.
    #[serde(default)]
    pub allowed_client_redirect_uris: Option<Vec<String>>,
    /// Google Workspace hosted domains whose members may log in, in addition to
    /// the admin email and the per-email allowlist.
    ///
    /// Matched against the Google ID token's `hd` claim, so only accounts truly
    /// hosted in the domain qualify.
    #[serde(default)]
    pub allowed_email_domains: Option<Vec<String>>,
    /// Exact verified email domains eligible for automatic Viewer membership.
    #[serde(default)]
    pub viewer_email_domains: Option<Vec<String>>,
    /// Exact https origins personal upstream OAuth may return the browser to.
    #[serde(default)]
    pub personal_oauth_return_origins: Option<Vec<String>>,
    /// Host-selected project for domain Viewers; never selected by a request.
    #[serde(default)]
    pub viewer_project_id: Option<String>,
    /// Active inbound human identity provider (google, authelia, linear, or
    /// oidc). Only an explicit value selects oidc.
    #[serde(default)]
    pub provider: Option<String>,
    /// Linear OAuth application client ID for an S256 PKCE login.
    #[serde(default)]
    pub linear_client_id: Option<String>,
    /// The exact Linear workspace UUID admitted by this gateway.
    #[serde(default)]
    pub linear_workspace_id: Option<String>,
    /// Sign in through this gateway upstream (the Linear MCP connector) and
    /// keep its grant. Its URL comes from that upstream's own config.
    #[serde(default)]
    pub linear_mcp_upstream: Option<String>,
    /// Issuer URL of an OpenID Connect login that takes public clients.
    #[serde(default)]
    pub oidc_issuer_url: Option<String>,
    /// Public client ID at that login. There is no secret.
    #[serde(default)]
    pub oidc_client_id: Option<String>,
    /// Authelia OpenID Connect issuer URL.
    #[serde(default)]
    pub authelia_issuer_url: Option<String>,
    /// Authelia confidential client ID.
    #[serde(default)]
    pub authelia_client_id: Option<String>,
    /// Authelia confidential client secret.
    #[serde(default)]
    pub authelia_client_secret: Option<String>,
    /// Exact explicitly trusted private issuer origin.
    #[serde(default)]
    pub authelia_trusted_private_origin: Option<String>,
    /// Optional PEM CA certificate used only for this exact Authelia origin.
    #[serde(default)]
    pub authelia_ca_certificate_path: Option<PathBuf>,
    /// Google OAuth client ID.
    #[serde(default)]
    pub google_client_id: Option<String>,
    /// Google OAuth client secret.
    #[serde(default)]
    pub google_client_secret: Option<String>,
    /// Optional callback path override.
    #[serde(default)]
    pub google_callback_path: Option<String>,
    /// Optional comma-separated scope list.
    #[serde(default)]
    pub google_scopes: Option<Vec<String>>,
    /// Optional access-token lifetime override in seconds.
    #[serde(default)]
    pub access_token_ttl_secs: Option<u64>,
    /// Optional refresh-token lifetime override in seconds.
    #[serde(default)]
    pub refresh_token_ttl_secs: Option<u64>,
    /// Optional authorization-code lifetime override in seconds.
    #[serde(default)]
    pub auth_code_ttl_secs: Option<u64>,
    /// Bootstrap admin Google email — required in oauth mode.
    #[serde(default)]
    pub admin_email: Option<String>,
    /// Per-IP rate limit for the dynamic-client-registration endpoint
    /// (requests per minute). Overridden by `LABBY_AUTH_REGISTER_REQUESTS_PER_MINUTE`.
    #[serde(default)]
    pub register_requests_per_minute: Option<u32>,
    /// Per-IP rate limit for the `/authorize` endpoint (requests per minute).
    /// Overridden by `LABBY_AUTH_AUTHORIZE_REQUESTS_PER_MINUTE`.
    #[serde(default)]
    pub authorize_requests_per_minute: Option<u32>,
    /// Per-IP rate limit for the `/token` endpoint (requests per minute).
    /// Overridden by `LABBY_AUTH_TOKEN_REQUESTS_PER_MINUTE`.
    #[serde(default)]
    pub token_requests_per_minute: Option<u32>,
    /// Out-of-band machine OAuth clients.
    #[serde(default)]
    pub machine_clients: Option<Vec<auth_config::MachineClientConfig>>,
    /// Trusted enterprise ID-JAG issuers.
    #[serde(default)]
    pub enterprise_issuers: Option<Vec<auth_config::EnterpriseIssuerConfig>>,
    /// Max in-flight OAuth state rows. Overridden by
    /// `LABBY_AUTH_MAX_PENDING_OAUTH_STATES`.
    #[serde(default)]
    pub max_pending_oauth_states: Option<usize>,
    /// Work around Codex clients that strip the RFC 9207 response issuer.
    /// Overridden by `LABBY_AUTH_CODEX_ISSUER_COMPATIBILITY`.
    #[serde(default)]
    pub codex_issuer_compatibility: Option<bool>,
}

const DEFAULT_CLIENT_REDIRECT_URI_PATTERNS: &[&str] = &[
    "https://antigravity.google/oauth-callback",
    "https://chatgpt.com/aip/plugin-callback",
    "https://chat.openai.com/aip/plugin-callback",
    "https://chatgpt.com/connector/oauth/*",
    "https://chatgpt.com/connector_platform_oauth_redirect",
    "https://claude.ai/api/mcp/auth_callback",
    "https://claude.com/api/mcp/auth_callback",
];

/// Resolve auth configuration from a full `LabConfig`.
///
/// This is the preferred entry point. Precedence for the public URL is:
/// 1. `[auth].public_url` (legacy field, preserved for backward compatibility)
/// 2. `[public_urls].app` (canonical new location)
/// 3. `LABBY_PUBLIC_URL` env var (handled downstream by [`resolve_auth`])
///
/// When `[auth].public_url` is absent, `[public_urls].app` is promoted into the
/// auth config so downstream code resolves a consistent effective URL.
pub fn resolve_auth_for_config(cfg: &LabConfig) -> Result<auth_config::AuthConfig> {
    // Compute the effective public URL: [auth].public_url > [public_urls].app.
    // The env var LABBY_PUBLIC_URL is handled downstream by resolve_auth().
    let effective_public_url = cfg
        .auth
        .as_ref()
        .and_then(|a| a.public_url.clone())
        .or_else(|| cfg.public_urls().app);

    // Build a synthetic auth config that overlays the effective public URL.
    let mut auth = cfg.auth.clone().unwrap_or_default();
    if auth.public_url.is_none() {
        auth.public_url = effective_public_url;
    }
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(key, _)| key != "LABBY_LINEAR_MCP_URL")
        .collect();
    let linear_upstream = env
        .iter()
        .find(|(key, _)| key == "LABBY_LINEAR_MCP_UPSTREAM")
        .map(|(_, value)| value.clone())
        .or_else(|| auth.linear_mcp_upstream.clone());
    if let Some(name) = linear_upstream.filter(|name| !name.trim().is_empty()) {
        let url = cfg
            .upstream
            .iter()
            .find(|upstream| upstream.name == name && upstream.oauth.is_some())
            .and_then(|upstream| upstream.url.clone())
            .with_context(|| {
                format!("linear_mcp_upstream `{name}` must be an HTTP upstream with an oauth block")
            })?;
        env.push(("LABBY_LINEAR_MCP_URL".into(), url));
    }
    resolve_auth_with_env(Some(&auth), env)
}

/// Resolve auth configuration from config file + environment variables.
///
/// Env vars take precedence over config file values.
/// Prefer [`resolve_auth_for_config`] when a full `LabConfig` is available,
/// so that `[public_urls].app` is used as a fallback for `LABBY_PUBLIC_URL`.
pub fn resolve_auth(config: Option<&AuthFileConfig>) -> Result<auth_config::AuthConfig> {
    resolve_auth_with_env(config, std::env::vars())
}

/// Name the variable an installation root was resolved from, so a root error
/// never blames `LABBY_HOME` for a `$HOME/.labby` default.
fn installation_root_variable(root_vars: &HashMap<String, String>) -> &'static str {
    let set = |name: &str| root_vars.get(name).is_some_and(|value| !value.is_empty());
    if set("LABBY_HOME") {
        "LABBY_HOME"
    } else if set("HOME") {
        "$HOME/.labby"
    } else if set("USERPROFILE") {
        "$USERPROFILE/.labby"
    } else {
        "LABBY_HOME, HOME, or USERPROFILE"
    }
}

/// A legacy `$HOME/.labby` OAuth authorization store that the resolved
/// installation root no longer points at.
///
/// The authorization store holds issued refresh tokens and registered OAuth
/// clients. Nothing here moves, copies, or deletes a file: an installation
/// that resolves a different root simply starts an empty store, and the
/// operator decides whether to move the legacy files or to point
/// `LABBY_AUTH_SQLITE_PATH` / `LABBY_AUTH_KEY_PATH` at them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyAuthStore {
    /// The store path the current configuration resolves, which does not exist.
    pub resolved: PathBuf,
    /// The existing `$HOME/.labby` store this installation no longer reads.
    pub legacy: PathBuf,
    /// The signing-key path paired with [`Self::resolved`].
    pub resolved_key: PathBuf,
    /// The signing-key path paired with [`Self::legacy`].
    pub legacy_key: PathBuf,
    /// Whether the legacy signing key exists alongside the database.
    pub legacy_key_exists: bool,
}

impl LegacyAuthStore {
    /// One operator-facing sentence naming both paths and the remedy.
    #[must_use]
    pub fn message(&self) -> String {
        let remedy = if self.legacy_key_exists {
            format!(
                "Move {} and {} to {} and {}, respectively, or set LABBY_AUTH_SQLITE_PATH and LABBY_AUTH_KEY_PATH to the existing files.",
                self.legacy.display(),
                self.legacy_key.display(),
                self.resolved.display(),
                self.resolved_key.display(),
            )
        } else {
            format!(
                "Move {} to {}, or set LABBY_AUTH_SQLITE_PATH to the existing database. The paired legacy signing key {} was not found, so do not claim or attempt to move it.",
                self.legacy.display(),
                self.resolved.display(),
                self.legacy_key.display(),
            )
        };
        format!(
            "OAuth authorization store {} does not exist, but {} does: this installation resolves a different root, so previously issued OAuth tokens and registered clients are not visible to it. {remedy} Labby never moves or deletes files for you.",
            self.resolved.display(),
            self.legacy.display(),
        )
    }
}

/// Detect a legacy `$HOME/.labby` authorization store left behind by an
/// installation that resolves a different root.
#[must_use]
pub fn legacy_auth_store(config: &auth_config::AuthConfig) -> Option<LegacyAuthStore> {
    legacy_auth_store_with(
        &config.sqlite_path,
        &config.key_path,
        |name| std::env::var_os(name),
        |path| path.exists(),
    )
}

fn legacy_auth_store_with(
    resolved: &Path,
    resolved_key: &Path,
    lookup: impl Fn(&str) -> Option<std::ffi::OsString>,
    exists: impl Fn(&Path) -> bool,
) -> Option<LegacyAuthStore> {
    let non_empty = |name: &str| lookup(name).filter(|value| !value.is_empty());
    // Only an explicitly relocated installation can leave a legacy store
    // behind; the default root is the legacy location.
    let installation_root =
        crate::installation::InstallationPaths::from_root(PathBuf::from(non_empty("LABBY_HOME")?))
            .ok()?
            .root()
            .to_path_buf();
    let home = non_empty("HOME").or_else(|| non_empty("USERPROFILE"))?;
    let legacy_root = PathBuf::from(home).join(".labby");
    if installation_root == legacy_root
        || resolved != installation_root.join("auth.db")
        || resolved_key != installation_root.join("auth-jwt.pem")
    {
        // Explicit auth path overrides are intentional and carry no evidence
        // that changing the installation root stranded a legacy store.
        return None;
    }
    let legacy = legacy_root.join("auth.db");
    let legacy_key = legacy_root.join("auth-jwt.pem");
    if legacy == resolved || exists(resolved) || !exists(&legacy) {
        return None;
    }
    Some(LegacyAuthStore {
        resolved: resolved.to_path_buf(),
        legacy,
        resolved_key: resolved_key.to_path_buf(),
        legacy_key_exists: exists(&legacy_key),
        legacy_key,
    })
}

/// Every setting that belongs to one inbound provider alone. The loader ignores
/// those of a provider that is not selected, and setup clears them when it
/// switches to another.
pub(crate) const fn provider_settings(
    provider: labby_auth::config::InboundProviderKind,
) -> &'static [&'static str] {
    use labby_auth::config::InboundProviderKind as Kind;
    match provider {
        Kind::Google => &[
            "LABBY_GOOGLE_CLIENT_ID",
            "LABBY_GOOGLE_CLIENT_SECRET",
            "LABBY_GOOGLE_CALLBACK_URL",
            "LABBY_GOOGLE_CALLBACK_PATH",
            "LABBY_GOOGLE_SCOPES",
        ],
        Kind::Authelia => &[
            "LABBY_AUTHELIA_ISSUER_URL",
            "LABBY_AUTHELIA_CLIENT_ID",
            "LABBY_AUTHELIA_CLIENT_SECRET",
            "LABBY_AUTHELIA_TRUSTED_PRIVATE_ORIGIN",
            "LABBY_AUTHELIA_CA_CERT_PATH",
        ],
        Kind::Linear => &[
            "LABBY_LINEAR_CLIENT_ID",
            "LABBY_LINEAR_WORKSPACE_ID",
            "LABBY_LINEAR_MCP_UPSTREAM",
            "LABBY_LINEAR_MCP_URL",
        ],
        Kind::Oidc => &["LABBY_OIDC_ISSUER_URL", "LABBY_OIDC_CLIENT_ID"],
    }
}

pub(crate) fn resolve_auth_with_env(
    config: Option<&AuthFileConfig>,
    env_vars: impl IntoIterator<Item = (String, String)>,
) -> Result<auth_config::AuthConfig> {
    let mut merged: HashMap<String, String> = HashMap::new();

    if let Some(config) = config {
        insert_if_some(&mut merged, "LABBY_AUTH_MODE", config.mode.clone());
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_ENABLE_DYNAMIC_REGISTRATION",
            config
                .enable_dynamic_registration
                .map(|enabled| enabled.to_string()),
        );
        insert_if_some(&mut merged, "LABBY_PUBLIC_URL", config.public_url.clone());
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_SQLITE_PATH",
            config
                .sqlite_path
                .as_ref()
                .map(|path| path.display().to_string()),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_KEY_PATH",
            config
                .key_path
                .as_ref()
                .map(|path| path.display().to_string()),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_BOOTSTRAP_SECRET",
            config.bootstrap_secret.clone(),
        );
        if let Some(patterns) = config.allowed_client_redirect_uris.as_ref() {
            merged.insert(
                "LABBY_AUTH_ALLOWED_REDIRECT_URIS".to_string(),
                patterns.join(","),
            );
        }
        if let Some(domains) = config.allowed_email_domains.as_ref() {
            merged.insert(
                "LABBY_AUTH_ALLOWED_EMAIL_DOMAINS".to_string(),
                domains.join(","),
            );
        }
        if let Some(domains) = config.viewer_email_domains.as_ref() {
            merged.insert(
                "LABBY_AUTH_VIEWER_EMAIL_DOMAINS".to_string(),
                domains.join(","),
            );
        }
        if let Some(origins) = config.personal_oauth_return_origins.as_ref() {
            merged.insert(
                "LABBY_AUTH_PERSONAL_OAUTH_RETURN_ORIGINS".to_string(),
                origins.join(","),
            );
        }
        insert_if_some(
            &mut merged,
            "LABBY_GOOGLE_CLIENT_ID",
            config.google_client_id.clone(),
        );
        insert_if_some(&mut merged, "LABBY_AUTH_PROVIDER", config.provider.clone());
        insert_if_some(
            &mut merged,
            "LABBY_LINEAR_CLIENT_ID",
            config.linear_client_id.clone(),
        );
        insert_if_some(
            &mut merged,
            "LABBY_LINEAR_WORKSPACE_ID",
            config.linear_workspace_id.clone(),
        );
        insert_if_some(
            &mut merged,
            "LABBY_LINEAR_MCP_UPSTREAM",
            config.linear_mcp_upstream.clone(),
        );
        insert_if_some(
            &mut merged,
            "LABBY_OIDC_ISSUER_URL",
            config.oidc_issuer_url.clone(),
        );
        insert_if_some(
            &mut merged,
            "LABBY_OIDC_CLIENT_ID",
            config.oidc_client_id.clone(),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTHELIA_ISSUER_URL",
            config.authelia_issuer_url.clone(),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTHELIA_CLIENT_ID",
            config.authelia_client_id.clone(),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTHELIA_CLIENT_SECRET",
            config.authelia_client_secret.clone(),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTHELIA_TRUSTED_PRIVATE_ORIGIN",
            config.authelia_trusted_private_origin.clone(),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTHELIA_CA_CERT_PATH",
            config
                .authelia_ca_certificate_path
                .as_ref()
                .map(|path| path.display().to_string()),
        );
        insert_if_some(
            &mut merged,
            "LABBY_GOOGLE_CLIENT_SECRET",
            config.google_client_secret.clone(),
        );
        insert_if_some(
            &mut merged,
            "LABBY_GOOGLE_CALLBACK_PATH",
            config.google_callback_path.clone(),
        );
        if let Some(scopes) = config.google_scopes.as_ref() {
            insert_if_some(&mut merged, "LABBY_GOOGLE_SCOPES", Some(scopes.join(",")));
        }
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_ACCESS_TOKEN_TTL_SECS",
            config.access_token_ttl_secs.map(|value| value.to_string()),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_REFRESH_TOKEN_TTL_SECS",
            config.refresh_token_ttl_secs.map(|value| value.to_string()),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_CODE_TTL_SECS",
            config.auth_code_ttl_secs.map(|value| value.to_string()),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_ADMIN_EMAIL",
            config.admin_email.clone(),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_REGISTER_REQUESTS_PER_MINUTE",
            config
                .register_requests_per_minute
                .map(|value| value.to_string()),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_AUTHORIZE_REQUESTS_PER_MINUTE",
            config
                .authorize_requests_per_minute
                .map(|value| value.to_string()),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_TOKEN_REQUESTS_PER_MINUTE",
            config
                .token_requests_per_minute
                .map(|value| value.to_string()),
        );
        if let Some(machine_clients) = config.machine_clients.as_ref() {
            merged.insert(
                "LABBY_AUTH_MACHINE_CLIENTS_JSON".to_string(),
                serde_json::to_string(machine_clients).context("serialize auth.machine_clients")?,
            );
        }
        if let Some(enterprise_issuers) = config.enterprise_issuers.as_ref() {
            merged.insert(
                "LABBY_AUTH_ENTERPRISE_ISSUERS_JSON".to_string(),
                serde_json::to_string(enterprise_issuers)
                    .context("serialize auth.enterprise_issuers")?,
            );
        }
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_MAX_PENDING_OAUTH_STATES",
            config
                .max_pending_oauth_states
                .map(|value| value.to_string()),
        );
        insert_if_some(
            &mut merged,
            "LABBY_AUTH_CODEX_ISSUER_COMPATIBILITY",
            config
                .codex_issuer_compatibility
                .map(|value| value.to_string()),
        );
    }

    let mut root_vars: HashMap<String, String> = HashMap::new();
    for (key, value) in env_vars {
        if matches!(key.as_str(), "LABBY_HOME" | "HOME" | "USERPROFILE") {
            root_vars.insert(key.clone(), value.clone());
        }
        if key.starts_with("LABBY_AUTH_")
            || key == "LABBY_PUBLIC_URL"
            || key.starts_with("LABBY_GOOGLE_")
            || key.starts_with("LABBY_AUTHELIA_")
            || key.starts_with("LABBY_LINEAR_")
            || key.starts_with("LABBY_OIDC_")
            || key == "LABBY_TOKEN_ENCRYPTION_KEY"
        {
            merged.insert(key, value);
        }
    }

    merged
        .entry("LABBY_AUTH_ALLOWED_REDIRECT_URIS".to_string())
        .or_insert_with(|| DEFAULT_CLIENT_REDIRECT_URI_PATTERNS.join(","));

    // An explicit provider selection owns precedence across configuration
    // sources. Settings of the providers that are not selected must not make an
    // env override appear ambiguous.
    if let Some(selected) = merged
        .get("LABBY_AUTH_PROVIDER")
        .and_then(|value| labby_auth::config::InboundProviderKind::parse(value))
    {
        for other in labby_auth::config::InboundProviderKind::ALL {
            if other != selected {
                for key in provider_settings(other) {
                    merged.remove(*key);
                }
            }
        }
    }

    let dynamic_registration = match merged
        .get("LABBY_AUTH_ENABLE_DYNAMIC_REGISTRATION")
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("true" | "1") => true,
        Some("false" | "0") => false,
        Some(_) => {
            anyhow::bail!("LABBY_AUTH_ENABLE_DYNAMIC_REGISTRATION must be true, false, 1, or 0")
        }
    };
    // The authorization store and signing key default into the same
    // installation root as config.toml, .env, and access.db. Without this, an
    // instance with an explicit LABBY_HOME silently shared `$HOME/.labby/auth.db`
    // with the operator's primary installation.
    let paths = crate::installation::InstallationPaths::resolve_with(|name| {
        root_vars.get(name).map(std::ffi::OsString::from)
    })
    .map_err(|error| {
        // Surfaces that print only the outer context still need the variable
        // the root came from and the typed cause, so both are in this message.
        let context = format!(
            "resolve the Labby installation root ({}) for the OAuth authorization store: {error}",
            installation_root_variable(&root_vars)
        );
        anyhow::Error::from(error).context(context)
    })?;
    let builder = auth_config::AuthConfigBuilder::new()
        .enable_dynamic_registration(dynamic_registration)
        .env_prefix("LABBY")
        .default_data_dir(paths.root());
    let resolved = builder
        .build_from_sources(merged)
        .map_err(anyhow::Error::from)?;
    if !resolved.viewer_email_domains.is_empty()
        && config
            .and_then(|config| config.viewer_project_id.as_deref())
            .is_none_or(|project| {
                project.is_empty()
                    || project.len() > 96
                    || project.trim() != project
                    || project.chars().any(char::is_control)
            })
    {
        anyhow::bail!("auth.viewer_project_id is required when viewer_email_domains is enabled");
    }
    Ok(resolved)
}

fn insert_if_some(target: &mut HashMap<String, String>, key: &str, value: Option<String>) {
    if let Some(value) = value
        && !value.trim().is_empty()
    {
        target.insert(key.to_string(), value);
    }
}

/// Load `.env` + `config.toml` from the standard locations.
///
/// These map to `LABBY_LOG` and `LABBY_LOG_FORMAT` env vars but live in TOML so
/// operators don't need to clutter `.env` with non-secret preferences.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogPreferences {
    /// Tracing filter directive (e.g. `"labby=info,labby_apis=warn"`).
    /// Overridden by `LABBY_LOG` env var.
    #[serde(default)]
    pub filter: Option<String>,
    /// Log format: `"text"` (default) or `"json"`.
    /// Overridden by `LABBY_LOG_FORMAT` env var.
    #[serde(default)]
    pub format: Option<String>,
    /// Force or disable ANSI color: `"force"`/`"always"`/`"1"` or
    /// `"plain"`/`"never"`/`"0"`. Overridden by `LABBY_LOG_COLOR` env var.
    /// This field is read directly from `config.toml` at startup, before
    /// `.env` loads, so it is the only reliable way to set log color from a
    /// file rather than real process/shell env.
    #[serde(default)]
    pub color: Option<String>,
    /// Directory for rolling log files. Defaults to `$LABBY_HOME/logs` when
    /// `LABBY_HOME` names an existing installation, else to `~/.local/share/labby/logs`.
    /// Overridden by `LABBY_LOG_DIR`, from the process environment or `.env`.
    #[serde(default)]
    pub dir: Option<PathBuf>,
}

/// Local-master log store and retention preferences.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalLogsPreferences {
    /// Optional path override for the embedded log store.
    #[serde(default)]
    pub store_path: Option<PathBuf>,
    /// Retention window in days.
    #[serde(default)]
    pub retention_days: Option<u64>,
    /// Max retained logical bytes. Oldest events are evicted first.
    #[serde(default)]
    pub max_bytes: Option<u64>,
    /// Bounded ingest queue size for the long-lived runtime.
    #[serde(default)]
    pub queue_capacity: Option<usize>,
    /// Bounded live-subscriber ring size for the SSE stream hub.
    #[serde(default)]
    pub subscriber_capacity: Option<usize>,
}

/// HTTP API preferences.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiPreferences {
    /// Additional CORS origins (comma-separated string or TOML array).
    /// Loopback origins are always included.
    /// Overridden by `LABBY_CORS_ORIGINS` env var.
    #[serde(default)]
    pub cors_origins: Vec<String>,
    /// Enable additional dev-only CORS origins (3000/5173/8080). Default: off.
    /// Overridden by `LABBY_DEV_MODE=1` env var.
    #[serde(default)]
    pub dev_mode: Option<bool>,
    /// Connect timeout in seconds for protected MCP route backends.
    /// Overridden by `LABBY_PROTECTED_MCP_CONNECT_TIMEOUT_SECS` env var.
    #[serde(default)]
    pub protected_mcp_connect_timeout_secs: Option<u64>,
    /// Trust reverse-proxy authority headers for virtual protected-route
    /// selection. Off by default: direct clients control these headers.
    #[serde(default)]
    pub trust_forwarded_headers: bool,
}

// `WebPreferences` moved to `labby_runtime::gateway_config`; re-exported above.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebUiAuthDisabledEnv {
    pub disabled: bool,
    pub source: &'static str,
    pub legacy_alias: bool,
}

pub fn resolve_web_ui_auth_disabled_env() -> Result<Option<WebUiAuthDisabledEnv>> {
    resolve_web_ui_auth_disabled_values(
        std::env::var(WEB_UI_AUTH_DISABLED_ENV).ok().as_deref(),
        std::env::var(WEB_UI_AUTH_DISABLED_LEGACY_ENV)
            .ok()
            .as_deref(),
    )
}

pub fn resolve_web_ui_auth_disabled_values(
    canonical: Option<&str>,
    legacy: Option<&str>,
) -> Result<Option<WebUiAuthDisabledEnv>> {
    if let Some(value) = canonical.filter(|value| !value.trim().is_empty()) {
        return Ok(Some(WebUiAuthDisabledEnv {
            disabled: parse_web_ui_auth_disabled_bool(WEB_UI_AUTH_DISABLED_ENV, value)?,
            source: WEB_UI_AUTH_DISABLED_ENV,
            legacy_alias: false,
        }));
    }

    if let Some(value) = legacy.filter(|value| !value.trim().is_empty()) {
        return Ok(Some(WebUiAuthDisabledEnv {
            disabled: parse_web_ui_auth_disabled_bool(WEB_UI_AUTH_DISABLED_LEGACY_ENV, value)?,
            source: WEB_UI_AUTH_DISABLED_LEGACY_ENV,
            legacy_alias: true,
        }));
    }

    Ok(None)
}

fn parse_web_ui_auth_disabled_bool(name: &str, value: &str) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => anyhow::bail!("invalid {name} value `{value}`; expected true/false or 1/0"),
    }
}

/// The ACP adapters the agent host starts. Claude and Codex left out run
/// the official adapter (`claude-agent-acp`, `codex-acp`) from `PATH`; any
/// other `[agent_host.<name>]` table adds an ACP agent under that name.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentHostPreferences {
    /// What the owner's other machines call this Labby once they join it. The
    /// host's name when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Offer agents the draft ACP v2, and use version 1 with those that do
    /// not speak it. Off by default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub acp_v2: bool,
    /// Who may run agents on the Claude and Codex logins of the user Labby
    /// runs as, by the owner id their accounts are filed under. Nobody by
    /// default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub machine_login_owners: Vec<String>,
    /// Most agents running at once, over all owners.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_running_sessions: Option<NonZeroUsize>,
    /// Most sessions created inside a minute, over all owners.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_new_sessions_per_minute: Option<NonZeroUsize>,
    /// Minutes since its last activity after which an agent with no turn and
    /// no client is stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_stop_minutes: Option<NonZeroU32>,
    /// Launch for Claude sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude: Option<labby_agent_host::provider::LaunchSpec>,
    /// Launch for Codex sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<labby_agent_host::provider::LaunchSpec>,
    /// Other ACP agents, by provider name. They bring their own login.
    #[serde(flatten)]
    pub agents: BTreeMap<labby_agent_host::ProviderKind, CustomAgentPreferences>,
}

impl AgentHostPreferences {
    /// The host's limits: the built-in ones, with those set here in place.
    #[must_use]
    pub fn limits(&self) -> labby_agent_host::host::Limits {
        let mut limits = labby_agent_host::host::Limits::default();
        if let Some(most) = self.max_running_sessions {
            limits.max_running_sessions = most.get();
        }
        if let Some(most) = self.max_new_sessions_per_minute {
            limits.storm_max_creations = most.get();
        }
        if let Some(minutes) = self.idle_stop_minutes {
            limits.idle_timeout = Duration::from_mins(minutes.get().into());
            // Looked at as often as it can pass, so a short one is kept.
            limits.reap_interval = limits.reap_interval.min(limits.idle_timeout);
        }
        limits
    }
}

/// One more ACP agent for the agent host.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomAgentPreferences {
    /// Name clients show; the provider name when left out.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "labby_agent_host::provider::not_blank"
    )]
    pub label: Option<String>,
    /// One line on what the agent is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Program name or path.
    #[serde(deserialize_with = "labby_agent_host::provider::not_blank")]
    pub command: String,
    /// Arguments, passed as given.
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment for the agent, on top of the allowlist.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// What clients sign in to for the agent, with AHP's `authenticate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<labby_agent_host::SignInSpec>,
}

/// Durable storage preferences for the principal-scoped File Stash.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileStashPreferences {
    /// Dedicated metadata and blob root. Defaults to `~/.labby/file-stash`.
    #[serde(default)]
    pub root: Option<PathBuf>,
    #[serde(default = "default_stash_file_bytes")]
    pub max_file_bytes: u64,
    #[serde(default = "default_stash_principal_bytes")]
    pub principal_quota_bytes: u64,
    #[serde(default = "default_stash_instance_bytes")]
    pub instance_quota_bytes: u64,
    #[serde(default = "default_stash_live_files")]
    pub max_live_files_per_principal: u32,
    #[serde(default = "default_stash_instance_live_files")]
    pub max_live_files_per_instance: u32,
    #[serde(default = "default_stash_page_size")]
    pub page_size: u16,
    #[serde(default = "default_stash_query_bytes")]
    pub max_query_bytes: usize,
    #[serde(default = "default_stash_header_bytes")]
    pub max_header_bytes: usize,
    #[serde(default = "default_stash_recipients")]
    pub grant_recipients_page_size: u16,
    #[serde(default = "default_stash_mcp_read_bytes")]
    pub max_mcp_read_bytes: u64,
    #[serde(default = "default_stash_queue_capacity")]
    pub queue_capacity: usize,
    #[serde(default = "default_stash_database_deadline_ms")]
    pub database_deadline_ms: u64,
    #[serde(default = "default_stash_principal_uploads")]
    pub max_concurrent_uploads_per_principal: usize,
    #[serde(default = "default_stash_instance_uploads")]
    pub max_concurrent_uploads_per_instance: usize,
    #[serde(default = "default_stash_downloads")]
    pub max_concurrent_downloads: usize,
    #[serde(default = "default_stash_mcp_reads")]
    pub max_concurrent_mcp_reads: usize,
    #[serde(default = "default_stash_idle_seconds")]
    pub upload_idle_seconds: u64,
    #[serde(default = "default_stash_total_seconds")]
    pub upload_total_seconds: u64,
    #[serde(default = "default_stash_idle_seconds")]
    pub download_idle_seconds: u64,
    #[serde(default = "default_stash_total_seconds")]
    pub download_total_seconds: u64,
    #[serde(default = "default_stash_pending_seconds")]
    pub pending_ttl_seconds: u64,
    #[serde(default = "default_stash_janitor_batch")]
    pub janitor_batch_size: usize,
    #[serde(default = "default_stash_janitor_backoff_seconds")]
    pub janitor_backoff_max_seconds: u64,
    #[serde(default = "default_stash_janitor_interval_seconds")]
    pub janitor_interval_seconds: u64,
}

impl Default for FileStashPreferences {
    fn default() -> Self {
        Self {
            root: None,
            max_file_bytes: default_stash_file_bytes(),
            principal_quota_bytes: default_stash_principal_bytes(),
            instance_quota_bytes: default_stash_instance_bytes(),
            max_live_files_per_principal: default_stash_live_files(),
            max_live_files_per_instance: default_stash_instance_live_files(),
            page_size: default_stash_page_size(),
            max_query_bytes: default_stash_query_bytes(),
            max_header_bytes: default_stash_header_bytes(),
            grant_recipients_page_size: default_stash_recipients(),
            max_mcp_read_bytes: default_stash_mcp_read_bytes(),
            queue_capacity: default_stash_queue_capacity(),
            database_deadline_ms: default_stash_database_deadline_ms(),
            max_concurrent_uploads_per_principal: default_stash_principal_uploads(),
            max_concurrent_uploads_per_instance: default_stash_instance_uploads(),
            max_concurrent_downloads: default_stash_downloads(),
            max_concurrent_mcp_reads: default_stash_mcp_reads(),
            upload_idle_seconds: default_stash_idle_seconds(),
            upload_total_seconds: default_stash_total_seconds(),
            download_idle_seconds: default_stash_idle_seconds(),
            download_total_seconds: default_stash_total_seconds(),
            pending_ttl_seconds: default_stash_pending_seconds(),
            janitor_batch_size: default_stash_janitor_batch(),
            janitor_backoff_max_seconds: default_stash_janitor_backoff_seconds(),
            janitor_interval_seconds: default_stash_janitor_interval_seconds(),
        }
    }
}

fn default_stash_file_bytes() -> u64 {
    104_857_600
}
fn default_stash_principal_bytes() -> u64 {
    1_073_741_824
}
fn default_stash_instance_bytes() -> u64 {
    10_737_418_240
}
fn default_stash_live_files() -> u32 {
    1_000
}
fn default_stash_instance_live_files() -> u32 {
    100_000
}
fn default_stash_page_size() -> u16 {
    50
}
fn default_stash_query_bytes() -> usize {
    128
}
fn default_stash_header_bytes() -> usize {
    16_384
}
fn default_stash_recipients() -> u16 {
    50
}
fn default_stash_mcp_read_bytes() -> u64 {
    10_485_760
}
fn default_stash_queue_capacity() -> usize {
    64
}
fn default_stash_database_deadline_ms() -> u64 {
    100
}
fn default_stash_principal_uploads() -> usize {
    2
}
fn default_stash_instance_uploads() -> usize {
    8
}
fn default_stash_downloads() -> usize {
    16
}
fn default_stash_mcp_reads() -> usize {
    4
}
fn default_stash_idle_seconds() -> u64 {
    30
}
fn default_stash_total_seconds() -> u64 {
    600
}
fn default_stash_pending_seconds() -> u64 {
    1_800
}
const STASH_PENDING_MARGIN_SECONDS: u64 = 60;
fn default_stash_janitor_batch() -> usize {
    100
}
fn default_stash_janitor_backoff_seconds() -> u64 {
    300
}
fn default_stash_janitor_interval_seconds() -> u64 {
    60
}

impl FileStashPreferences {
    fn validate(&self) -> Result<(), ConfigError> {
        let valid = (1..=1_073_741_824).contains(&self.max_file_bytes)
            && (self.max_file_bytes..=107_374_182_400).contains(&self.principal_quota_bytes)
            && (self.principal_quota_bytes..=1_099_511_627_776)
                .contains(&self.instance_quota_bytes)
            && (1..=100_000).contains(&self.max_live_files_per_principal)
            && (self.max_live_files_per_principal..=1_000_000)
                .contains(&self.max_live_files_per_instance)
            && (1..=200).contains(&self.page_size)
            && (1..=1_024).contains(&self.max_query_bytes)
            && (1..=65_536).contains(&self.max_header_bytes)
            && (1..=200).contains(&self.grant_recipients_page_size)
            && (1..=26_214_400).contains(&self.max_mcp_read_bytes)
            && (1..=1_024).contains(&self.queue_capacity)
            && (1..=30_000).contains(&self.database_deadline_ms)
            && (1..=2).contains(&self.max_concurrent_uploads_per_principal)
            && (self.max_concurrent_uploads_per_principal..=8)
                .contains(&self.max_concurrent_uploads_per_instance)
            && (1..=256).contains(&self.max_concurrent_downloads)
            && (1..=4).contains(&self.max_concurrent_mcp_reads)
            && (1..=30).contains(&self.upload_idle_seconds)
            && (self.upload_idle_seconds..=600).contains(&self.upload_total_seconds)
            && (1..=30).contains(&self.download_idle_seconds)
            && (self.download_idle_seconds..=600).contains(&self.download_total_seconds)
            && self.pending_ttl_seconds
                >= self
                    .upload_total_seconds
                    .saturating_add(STASH_PENDING_MARGIN_SECONDS)
            && self.pending_ttl_seconds <= 1_800
            && (1..=100).contains(&self.janitor_batch_size)
            && (1..=300).contains(&self.janitor_backoff_max_seconds)
            && (1..=3_600).contains(&self.janitor_interval_seconds)
            && self.janitor_backoff_max_seconds >= self.janitor_interval_seconds;
        if !valid {
            return Err(ConfigError::InvalidSection {
                section: "file_stash",
                reason: "limits must be positive and within their documented safety bounds".into(),
            });
        }
        Ok(())
    }
}

/// OAuth local relay preferences.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OauthPreferences {
    /// Named callback relay targets.
    #[serde(default)]
    pub machines: BTreeMap<String, OauthMachineConfig>,
}

/// A named OAuth callback relay target.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OauthMachineConfig {
    /// Full callback target base URL.
    pub target_url: String,
    /// Optional operator-facing description.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional preferred callback port for the browser-local listener.
    #[serde(default)]
    pub default_port: Option<u16>,
}

/// Admin tool settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminPreferences {
    /// Enable the `lab_admin` MCP tool. Default: `false`.
    /// Overridden by `LABBY_ADMIN_ENABLED=1` env var.
    #[serde(default)]
    pub enabled: bool,
}

/// Per-service preference overrides (non-secret values only).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServicePreferences {
    /// Enable built-in integrations that call external service APIs.
    ///
    /// Default: true. When false, runtime registries keep bootstrap/operator
    /// tools available but remove built-in upstream API integrations.
    #[serde(default = "default_true")]
    pub built_in_upstream_apis_enabled: bool,
    /// Tailscale preferences.
    #[serde(default)]
    pub tailscale: TailscalePreferences,
}

impl Default for ServicePreferences {
    fn default() -> Self {
        Self {
            built_in_upstream_apis_enabled: true,
            tailscale: TailscalePreferences::default(),
        }
    }
}

/// Tailscale non-secret preferences.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TailscalePreferences {
    /// Tailnet name. Overridden by `TAILSCALE_TAILNET` env var.
    /// Default: `"-"` (auto-detect).
    #[serde(default)]
    pub tailnet: Option<String>,
}

/// `[setup]` preferences: operator toggles for `labby setup --provision`.
///
/// These are non-secret capabilities that provision can install on demand,
/// left out of the default plan to keep it small. Env overrides still apply.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupPreferences {
    /// Install `android-sdk` during provision. Needed only by the
    /// claude-in-mobile MCP server. Default: false.
    /// Env override: `LABBY_ENABLE_ANDROID_SDK=1`.
    #[serde(default)]
    pub install_android_sdk: Option<bool>,
}

/// Load `config.toml` only — no `.env`, no side effects beyond file reads.
///
/// Called early in `main()` before tracing is initialized so that `[log]`
/// preferences can feed into `init_tracing()`. Safe to call before any
/// other subsystem.
///
/// Config TOML resolves from the one installation root selected by
/// `LABBY_HOME`, normally `~/.labby/config.toml`.
pub fn load_toml(candidates: &[PathBuf]) -> Result<LabConfig> {
    // Do not let an explicitly invalid LABBY_HOME silently fall through to a
    // different installation's user-home config.
    if std::env::var_os("LABBY_HOME").is_some_and(|value| !value.is_empty()) {
        crate::installation::InstallationPaths::resolve().context("invalid explicit LABBY_HOME")?;
    }
    load_toml_from_paths(candidates)
}

/// Load an already-authoritative fixed path without consulting caller process
/// root variables. Used for lifecycle management of the fixed daemon account.
pub(crate) fn load_toml_from_fixed_root(candidates: &[PathBuf]) -> Result<LabConfig> {
    load_toml_from_paths(candidates)
}

fn load_toml_from_paths(candidates: &[PathBuf]) -> Result<LabConfig> {
    for path in candidates {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
            Ok(_) => {
                let lock = host_write::HostConfigLock::acquire(path)
                    .map_err(|error| host_config_open_error(path, error))?;
                let raw = lock.read_raw()?;
                // Before anything else reads the text, so no later error can
                // carry the parser's own message, which quotes the file.
                ensure_toml_syntax(path, &raw)?;
                reject_unsupported_config_version(&raw)
                    .with_context(|| format!("invalid config {}", path.display()))?;
                validate_top_level_extension_boundary(&raw)
                    .with_context(|| format!("failed to parse {}", path.display()))?;
                reject_leftover_virtual_server_limits(&raw)
                    .with_context(|| format!("invalid config {}", path.display()))?;
                let mut cfg = toml::from_str::<LabConfig>(&raw)
                    .map_err(|_| anyhow::anyhow!(parse_failure_context(path, &raw)))?;
                cfg.normalize_protected_mcp_routes()
                    .with_context(|| format!("invalid config {}", path.display()))?;
                // Validate all upstream configs eagerly at startup so that
                // invalid configuration (conflicting auth, bad URL scheme, etc.)
                // is discovered immediately rather than at first OAuth attempt.
                cfg.validate()
                    .with_context(|| format!("invalid config {}", path.display()))?;
                return Ok(cfg);
            }
        }
    }
    Ok(LabConfig::default())
}

/// Refuse text that is not TOML, naming the line but never its contents.
fn ensure_toml_syntax(path: &Path, raw: &str) -> Result<()> {
    raw.parse::<toml::Table>()
        .map(drop)
        .map_err(|_| anyhow::anyhow!(parse_failure_context(path, raw)))
}

/// Identify the requested config, keeping the existing safe reason and error chain.
fn host_config_open_error(path: &Path, error: host_write::HostWriteError) -> anyhow::Error {
    anyhow::Error::new(error).context(format!("could not open config {}", path.display()))
}

#[cfg(test)]
#[path = "config/open_diagnostic_tests.rs"]
mod open_diagnostic_tests;

/// `failed to parse <path>`, plus the key and line it failed on when known.
/// Never the rejected text: `config.toml` can hold secrets, and this reaches
/// terminals, logs, and API answers. Callers drop the parser's own error.
pub(crate) fn parse_failure_context(path: &Path, raw: &str) -> String {
    match labby_runtime::gateway_config::describe_config_parse_error::<LabConfig>(raw) {
        Some(detail) => format!("failed to parse {}: {detail}", path.display()),
        None => format!("failed to parse {}", path.display()),
    }
}

/// Labby-owned app-surface sections that `raw` (a `config.toml` document)
/// does not declare and therefore inherits from code defaults. `code_mode`
/// keeps text execution enabled while its inspector UI defaults off; `mcp_apps`
/// keeps every Labby-owned MCP App UI opt-in. Startup names inherited sections
/// once so operators can see which defaults were applied. Unparseable input
/// yields nothing; the config loader owns that error.
#[must_use]
pub fn inherited_app_surface_sections(raw: &str) -> Vec<&'static str> {
    let Ok(table) = raw.parse::<toml::Table>() else {
        return Vec::new();
    };
    ["code_mode", "mcp_apps"]
        .into_iter()
        .filter(|section| !table.contains_key(*section))
        .collect()
}

/// Run the validations beyond [`LabConfig::validate`] that stop `labby serve`:
/// the gateway's own, the Artifact private-host policy, and `[openapi]`.
///
/// Every place that must know whether serve would start on a config asks here:
/// the startup fallback, the last-good copy, and the preflight checks.
pub(crate) fn validate_for_serve(config: &LabConfig) -> Result<()> {
    config
        .artifact_private_hosts()
        .map(drop)
        .map_err(anyhow::Error::msg)
        .context("validate Artifact private hosts")?;
    #[cfg(feature = "gateway")]
    {
        // Credentials come from the environment and never make this fail.
        load_openapi_provider_config(&config.openapi, &|_| None)
            .context("validate OpenAPI providers")?;
        labby_gateway::gateway::config::validate_startup_config(config.to_gateway_config())
            .map_err(|error| {
                anyhow::anyhow!(
                    "gateway configuration failed validation: {}",
                    error.user_message()
                )
            })?;
    }
    Ok(())
}

/// The copy of `config.toml` that `labby serve` last accepted, kept beside it so
/// it can still start after a bad hand edit.
pub(crate) use labby_runtime::gateway_config::last_good_config_path;

/// Save `path` as the last good config, if `labby serve` would start on it.
pub(crate) fn remember_last_good_config(path: &Path) -> Result<()> {
    let raw = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    remember_last_good_text(path, &raw)
}

/// Save `raw`, the text of `path` that a reload applied, as its last-good copy.
pub(crate) fn remember_last_good_text(path: &Path, raw: &str) -> Result<()> {
    refuse_emptied_config(path, raw)?;
    validate_for_serve(&parse_snapshot(raw)?)?;
    let last_good = last_good_config_path(path);
    if std::fs::read_to_string(&last_good).is_ok_and(|saved| saved == raw) {
        return Ok(());
    }
    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    // It can hold secrets, so it gets config.toml's private permissions before any bytes land.
    let mut tmp = labby_runtime::private_temp::new_in(parent)?;
    secret_files::restrict_secret_file_permissions(tmp.path())?;
    tmp.write_all(raw.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(&last_good)
        .with_context(|| format!("write {}", last_good.display()))?;
    Ok(())
}

/// Load the last good copy of `path`, for a daemon whose `config.toml` is broken.
pub(crate) fn load_last_good_config(path: &Path) -> Result<LabConfig> {
    let last_good = last_good_config_path(path);
    let raw = std::fs::read_to_string(&last_good)
        .with_context(|| format!("read {}", last_good.display()))?;
    parse_snapshot(&raw)
        .and_then(|config| validate_for_serve(&config).map(|()| config))
        .with_context(|| format!("invalid {}", last_good.display()))
}

/// Refuse a blank `config.toml` beside a last good copy that has content.
fn refuse_emptied_config(path: &Path, raw: &str) -> Result<()> {
    match labby_runtime::gateway_config::emptied_config_problem(path, raw) {
        Some(problem) => Err(anyhow::anyhow!(problem)),
        None => Ok(()),
    }
}

/// Parse and validate an offline snapshot without acquiring a writer or applying environment state.
pub(crate) fn parse_snapshot(raw: &str) -> Result<LabConfig> {
    reject_unsupported_config_version(raw)?;
    // The detail names the key, line and column but never the value, which may
    // be a secret.
    let describe = || {
        let detail = labby_runtime::gateway_config::describe_config_parse_error::<LabConfig>(raw)
            .unwrap_or_else(|| "invalid configuration type or syntax".to_string());
        anyhow::anyhow!("Invalid config.toml: {detail}")
    };
    raw.parse::<toml::Table>().map_err(|_| describe())?;
    validate_top_level_extension_boundary(raw)
        .map_err(|_| anyhow::anyhow!("Invalid top-level TOML structure in config.toml"))?;
    reject_leftover_virtual_server_limits(raw)?;
    let mut config: LabConfig = toml::from_str(raw).map_err(|_| describe())?;
    config.normalize_protected_mcp_routes()?;
    config.validate()?;
    Ok(config)
}

/// Top-level `config.toml` names Labby owns; any other top-level name must be
/// an extension table.
pub(crate) const OWNED_TOP_LEVEL_KEYS: &[&str] = &[
    "config_version",
    "depot",
    "cli",
    "output",
    "mcp",
    "proxy",
    "log",
    "local_logs",
    "api",
    "web",
    "file_stash",
    "oauth",
    "admin",
    "services",
    "setup",
    "auth",
    "code_mode",
    "mcp_apps",
    "artifacts",
    "skill_library",
    "skills",
    "upstream_request_timeout_ms",
    "upstream_relay_timeout_ms",
    "upstream",
    "upstream_import_tombstones",
    "upstream_pending",
    "gateway_import_mode",
    "loadouts",
    "protected_mcp_routes",
    "public_urls",
    "gateway",
    "openapi",
];

/// The sections `LabConfig::apply_gateway_config` writes. A gateway mutation
/// replaces all of them in `config.toml`.
#[cfg(feature = "gateway")]
pub(crate) const GATEWAY_OWNED_KEYS: &[&str] = &[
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
];

/// Not a registered service: a route or Loadout names it to give its clients the
/// Skills extension.
const SKILLS_ROUTE_SERVICE: &str = "skills";

/// Built-in services that earlier releases had. A protected route or Loadout
/// that still lists one keeps working for the rest of what it lists: the name
/// matches nothing, and the startup checks report it.
const RETIRED_SERVICES: &[&str] = &[
    "acp",
    "acp_registry",
    "agents",
    "artifact_publish",
    "bundles",
    "depot_publish",
    "deploy",
    "dev_containers",
    "device",
    "fs",
    "jobs",
    "logs",
    "marketplace",
    "mcpregistry",
    "projects",
    "sources",
    "tasks",
    "uploads",
];

/// One operator-facing message per enabled protected route or Loadout that
/// lists services this release no longer has.
#[must_use]
pub(crate) fn retired_service_references(config: &LabConfig) -> Vec<(String, String)> {
    let listed = |owner: String, key: String, services: &[String]| {
        let retired: Vec<String> = services
            .iter()
            .filter(|service| RETIRED_SERVICES.contains(&service.as_str()))
            .map(|service| format!("`{service}`"))
            .collect();
        (!retired.is_empty()).then(|| {
            let message = format!(
                "{owner} lists built-in services this Labby no longer has: {}. They are ignored and the rest still applies; remove them from `services`.",
                retired.join(", ")
            );
            (key, message)
        })
    };
    let routes = config
        .protected_mcp_routes
        .iter()
        .filter(|route| route.enabled)
        .filter_map(|route| match &route.target {
            Some(ProtectedMcpRouteTarget::GatewaySubset(target)) => listed(
                format!("protected MCP route `{}`", route.name),
                "protected_mcp_routes.target.services".to_owned(),
                &target.services,
            ),
            _ => None,
        });
    let loadouts = config.loadouts.iter().filter_map(|loadout| {
        listed(
            format!("loadout `{}`", loadout.name),
            "loadouts.services".to_owned(),
            &loadout.services,
        )
    });
    routes.chain(loadouts).collect()
}

/// Top-level names older releases wrote and this one ignores. They are arrays,
/// so without this list the extension rule below would stop an upgraded
/// installation from starting. Config writes leave them in the file.
const LEGACY_VIRTUAL_SERVER_KEYS: &[&str] = &["virtual_servers", "quarantined_virtual_servers"];

/// Name an unsupported `config_version` before the settings around it are
/// judged: a newer file can hold settings this build does not know, and those
/// errors would hide the reason. Text that is not TOML, or a version that is not
/// a `u32`, is left to the parser's own error.
fn reject_unsupported_config_version(raw: &str) -> Result<(), ConfigError> {
    let found = raw
        .parse::<toml::Table>()
        .ok()
        .and_then(|table| table.get("config_version")?.as_integer())
        .and_then(|version| u32::try_from(version).ok());
    match found {
        Some(found) => check_config_version(found),
        None => Ok(()),
    }
}

fn check_config_version(found: u32) -> Result<(), ConfigError> {
    if found == CURRENT_CONFIG_VERSION {
        return Ok(());
    }
    Err(ConfigError::UnsupportedConfigVersion {
        found,
        supported: CURRENT_CONFIG_VERSION,
    })
}

fn validate_top_level_extension_boundary(raw: &str) -> Result<()> {
    let table = raw.parse::<toml::Table>()?;
    for (key, value) in table {
        if !OWNED_TOP_LEVEL_KEYS.contains(&key.as_str())
            && !LEGACY_VIRTUAL_SERVER_KEYS.contains(&key.as_str())
            && !value.is_table()
        {
            anyhow::bail!("unknown top-level scalar `{key}`; extensions must use a named table")
        }
    }
    Ok(())
}

/// Refuse a leftover `[[virtual_servers]]` entry that limited a built-in
/// service this build still has. Older releases enforced those limits, so
/// ignoring one would expose what its operator had hidden.
///
/// Entries for services Labby no longer has, and entries that limited nothing,
/// are ignored. Quarantined entries were never enforced.
fn reject_leftover_virtual_server_limits(raw: &str) -> Result<()> {
    let table = raw.parse::<toml::Table>()?;
    let Some(entries) = table.get("virtual_servers").and_then(toml::Value::as_array) else {
        return Ok(());
    };
    let registry = crate::registry::build_docs_registry();
    for entry in entries {
        let name = |key: &str| entry.get(key).and_then(toml::Value::as_str);
        let Some(service) = [name("service"), name("id")]
            .into_iter()
            .flatten()
            .find(|service| registry.service(service).is_some())
        else {
            continue;
        };
        let flag = |table: Option<&toml::Value>, key: &str| {
            table
                .and_then(|table| table.get(key))
                .and_then(toml::Value::as_bool)
                .unwrap_or(false)
        };
        let surfaces = entry.get("surfaces");
        let unlimited = flag(Some(entry), "enabled")
            && ["cli", "api", "mcp"]
                .into_iter()
                .all(|surface| flag(surfaces, surface))
            && entry
                .get("mcp_policy")
                .and_then(|policy| policy.get("allowed_actions"))
                .and_then(toml::Value::as_array)
                .is_none_or(Vec::is_empty);
        if !unlimited {
            anyhow::bail!(
                "[[virtual_servers]] limits the built-in service `{service}`, and Labby no longer supports virtual servers; delete that entry to start with `{service}` available"
            )
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConfigScalarValue {
    Bool(bool),
    I64(i64),
    String(String),
    StringList(Vec<String>),
    UnsetOptional,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigScalarPatch {
    pub path: String,
    pub value: ConfigScalarValue,
}

impl ConfigScalarPatch {
    #[must_use]
    pub fn new(path: impl Into<String>, value: ConfigScalarValue) -> Self {
        Self {
            path: path.into(),
            value,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ConfigPatchOutcome {
    pub config: LabConfig,
    pub backup_path: Option<PathBuf>,
    /// A durable commit succeeded, but best-effort backup maintenance did not.
    /// Callers must report this without claiming the requested mutation failed.
    pub maintenance_warning: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExpectedConfigScalar {
    pub path: String,
    pub value: serde_json::Value,
}

impl ExpectedConfigScalar {
    #[must_use]
    pub fn new(path: impl Into<String>, value: serde_json::Value) -> Self {
        Self {
            path: path.into(),
            value,
        }
    }
}

fn inline_table_to_table(inline: &toml_edit::InlineTable) -> toml_edit::Table {
    let mut table = toml_edit::Table::new();
    for (key, value) in inline {
        table[key] = toml_edit::Item::Value(value.clone());
    }
    table
}

fn set_toml_scalar_path(
    document: &mut toml_edit::DocumentMut,
    dotted_path: &str,
    value: ConfigScalarValue,
) -> Result<()> {
    let parts: Vec<&str> = dotted_path
        .split('.')
        .filter(|part| !part.is_empty())
        .collect();
    anyhow::ensure!(!parts.is_empty(), "config path must not be empty");
    let (leaf, parents) = parts.split_last().expect("non-empty parts");
    let mut item = document.as_item_mut();
    for part in parents {
        let table = item
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("config parent `{part}` is not a table"))?;
        if !table.contains_key(part) {
            table.insert(part, toml_edit::Item::Table(toml_edit::Table::new()));
        }
        let child = table
            .get_mut(part)
            .ok_or_else(|| anyhow::anyhow!("config parent `{part}` was not created"))?;
        if !child.is_table() {
            let converted = child
                .as_value()
                .and_then(toml_edit::Value::as_inline_table)
                .map(inline_table_to_table);
            if let Some(table) = converted {
                *child = toml_edit::Item::Table(table);
            } else {
                anyhow::bail!("config parent `{part}` is not a table");
            }
        }
        item = child;
    }
    if matches!(value, ConfigScalarValue::UnsetOptional) {
        if let Some(table) = item.as_table_mut() {
            table.remove(leaf);
            return Ok(());
        }
        anyhow::bail!("config parent for `{dotted_path}` is not a table");
    }
    item[*leaf] = toml_edit::Item::Value(match value {
        ConfigScalarValue::Bool(value) => toml_edit::Value::from(value),
        ConfigScalarValue::I64(value) => toml_edit::Value::from(value),
        ConfigScalarValue::String(value) => toml_edit::Value::from(value),
        ConfigScalarValue::StringList(values) => {
            let mut array = toml_edit::Array::default();
            for value in values {
                array.push(value);
            }
            toml_edit::Value::Array(array)
        }
        ConfigScalarValue::UnsetOptional => unreachable!("handled above"),
    });
    Ok(())
}

pub fn patch_config_scalars(
    path: &Path,
    entries: &[ConfigScalarPatch],
) -> Result<ConfigPatchOutcome> {
    patch_config_scalars_checked(path, entries, &[])
}

pub fn patch_config_scalars_checked(
    path: &Path,
    entries: &[ConfigScalarPatch],
    expected: &[ExpectedConfigScalar],
) -> Result<ConfigPatchOutcome> {
    // A gateway mutation reads the file, works, and then writes back every
    // section it owns. Take its lease for those keys, or it would undo this
    // write. Other keys are re-read under the file lock on every such write.
    #[cfg(feature = "gateway")]
    if entries
        .iter()
        .any(|entry| is_gateway_owned_key(&entry.path))
    {
        return labby_gateway::gateway::manager::with_config_mutation_lease(path, || {
            patch_config_scalars_locked(path, entries, expected)
        })?;
    }
    patch_config_scalars_locked(path, entries, expected)
}

/// Whether `dotted_path` lies in a section `LabConfig::apply_gateway_config`
/// overwrites.
#[cfg(feature = "gateway")]
fn is_gateway_owned_key(dotted_path: &str) -> bool {
    let section = dotted_path.split('.').next().unwrap_or_default();
    GATEWAY_OWNED_KEYS.contains(&section)
}

fn patch_config_scalars_locked(
    path: &Path,
    entries: &[ConfigScalarPatch],
    expected: &[ExpectedConfigScalar],
) -> Result<ConfigPatchOutcome> {
    let host_lock = host_write::HostConfigLock::acquire(path)?;
    let raw = host_lock.read_raw()?;
    let mut document = raw
        .parse::<toml_edit::DocumentMut>()
        .map_err(|_| anyhow::anyhow!(parse_failure_context(path, &raw)))?;
    if !expected.is_empty() {
        reject_unsupported_config_version(&raw)
            .with_context(|| format!("invalid config {}", path.display()))?;
        let mut current_cfg = toml::from_str::<LabConfig>(&raw)
            .map_err(|_| anyhow::anyhow!(parse_failure_context(path, &raw)))?;
        current_cfg
            .normalize_protected_mcp_routes()
            .with_context(|| format!("invalid config {}", path.display()))?;
        current_cfg
            .validate()
            .with_context(|| format!("invalid config {}", path.display()))?;
        for item in expected {
            let current = config_json_value_for_path(&current_cfg, &item.path);
            anyhow::ensure!(
                current == item.value,
                "setting `{}` changed since it was loaded",
                item.path
            );
        }
    }
    for entry in entries {
        set_toml_scalar_path(&mut document, &entry.path, entry.value.clone())
            .with_context(|| format!("failed to patch {}", entry.path))?;
    }
    if document.to_string() != raw && !document.contains_key("config_version") {
        document["config_version"] = toml_edit::value(i64::from(CURRENT_CONFIG_VERSION));
    }
    let patched = document.to_string();
    reject_unsupported_config_version(&patched)
        .with_context(|| format!("invalid patched config {}", path.display()))?;
    let mut cfg = toml::from_str::<LabConfig>(&patched)
        .map_err(|_| anyhow::anyhow!("patched: {}", parse_failure_context(path, &patched)))?;
    cfg.normalize_protected_mcp_routes()
        .with_context(|| format!("invalid patched config {}", path.display()))?;
    cfg.validate()
        .with_context(|| format!("invalid patched config {}", path.display()))?;

    if patched == raw {
        return Ok(ConfigPatchOutcome {
            config: cfg,
            backup_path: None,
            maintenance_warning: None,
        });
    }

    let backup_path = if path.exists() {
        Some(create_config_backup(
            path,
            raw.as_bytes(),
            secret_files::restrict_secret_file_permissions,
        )?)
    } else {
        None
    };
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    host_lock.write(&patched)?;
    let maintenance_warning = (|| -> Result<()> {
        #[cfg(test)]
        if parent
            .join(".labby-test-config-maintenance-failure")
            .exists()
        {
            anyhow::bail!("injected post-commit maintenance failure");
        }
        sync_config_parent(parent)
            .with_context(|| format!("parent sync failed for {}", path.display()))?;
        if prune_config_backups(path, CONFIG_BACKUP_RETENTION)? > 0 {
            sync_config_parent(parent)
                .with_context(|| format!("backup-prune sync failed for {}", path.display()))?;
        }
        Ok(())
    })()
    .err()
    .map(|error| {
        format!("configuration was committed, but post-commit maintenance failed: {error:#}")
    });

    Ok(ConfigPatchOutcome {
        config: cfg,
        backup_path,
        maintenance_warning,
    })
}

#[cfg(unix)]
fn sync_config_parent(parent: &Path) -> std::io::Result<()> {
    OpenOptions::new().read(true).open(parent)?.sync_all()
}

#[cfg(windows)]
fn sync_config_parent(_parent: &Path) -> std::io::Result<()> {
    Ok(())
}

pub(crate) fn config_json_value_for_path(cfg: &LabConfig, path: &str) -> serde_json::Value {
    match path {
        "output.format" => serde_json::json!(cfg.output.format),
        "mcp.transport" => serde_json::json!(cfg.mcp.transport),
        "mcp.host" => serde_json::json!(cfg.mcp.host),
        "mcp.port" => serde_json::json!(cfg.mcp.port),
        "mcp.allowed_hosts" => serde_json::json!(cfg.mcp.allowed_hosts),
        "log.filter" => serde_json::json!(cfg.log.filter),
        "log.format" => serde_json::json!(cfg.log.format),
        "local_logs.retention_days" => {
            serde_json::json!(
                cfg.local_logs
                    .as_ref()
                    .and_then(|value| value.retention_days)
            )
        }
        "local_logs.max_bytes" => {
            serde_json::json!(cfg.local_logs.as_ref().and_then(|value| value.max_bytes))
        }
        "local_logs.queue_capacity" => {
            serde_json::json!(
                cfg.local_logs
                    .as_ref()
                    .and_then(|value| value.queue_capacity)
            )
        }
        "local_logs.subscriber_capacity" => {
            serde_json::json!(
                cfg.local_logs
                    .as_ref()
                    .and_then(|value| value.subscriber_capacity)
            )
        }
        "api.cors_origins" => serde_json::json!(cfg.api.cors_origins),
        "web.assets_dir" => {
            serde_json::json!(
                cfg.web
                    .assets_dir
                    .as_ref()
                    .map(|path| path.display().to_string())
            )
        }
        "public_urls.app" => {
            serde_json::json!(cfg.public_urls.as_ref().and_then(|value| value.app.clone()))
        }
        "public_urls.mcp_gateway" => serde_json::json!(
            cfg.public_urls
                .as_ref()
                .and_then(|value| value.mcp_gateway.clone())
        ),
        "services.built_in_upstream_apis_enabled" => {
            serde_json::json!(cfg.services.built_in_upstream_apis_enabled)
        }
        "services.tailscale.tailnet" => serde_json::json!(cfg.services.tailscale.tailnet),
        "admin.enabled" => serde_json::json!(cfg.admin.enabled),
        "code_mode.trace_params" => serde_json::json!(cfg.code_mode.trace_params),
        "code_mode.timeout_ms" => serde_json::json!(cfg.code_mode.timeout_ms),
        "code_mode.max_source_bytes" => serde_json::json!(cfg.code_mode.max_source_bytes),
        "code_mode.max_response_bytes" => serde_json::json!(cfg.code_mode.max_response_bytes),
        "code_mode.max_response_tokens" => serde_json::json!(cfg.code_mode.max_response_tokens),
        "code_mode.max_programmatic_response_bytes" => {
            serde_json::json!(cfg.code_mode.max_programmatic_response_bytes)
        }
        "code_mode.token_estimate_divisor" => {
            serde_json::json!(cfg.code_mode.token_estimate_divisor)
        }
        "code_mode.max_log_entries" => serde_json::json!(cfg.code_mode.max_log_entries),
        "code_mode.max_log_bytes" => serde_json::json!(cfg.code_mode.max_log_bytes),
        "gateway_import_mode" => serde_json::json!(cfg.gateway_import_mode),
        "gateway.extra_stdio_commands" => serde_json::json!(cfg.gateway.extra_stdio_commands),
        "upstream_request_timeout_ms" => serde_json::json!(cfg.upstream_request_timeout_ms),
        "upstream_relay_timeout_ms" => serde_json::json!(cfg.upstream_relay_timeout_ms),
        "web.disable_auth" => serde_json::json!(cfg.web.disable_auth),
        "auth" => serde_json::to_value(&cfg.auth).unwrap_or(serde_json::Value::Null),
        "code_mode.enabled" => serde_json::json!(cfg.code_mode.enabled),
        "gateway.auto_reconnect" => serde_json::json!(cfg.gateway.auto_reconnect),
        "gateway.disable_spawn_guard" => serde_json::json!(cfg.gateway.disable_spawn_guard),
        "oauth.machines" => {
            serde_json::to_value(&cfg.oauth.machines).unwrap_or(serde_json::Value::Null)
        }
        "upstream" => serde_json::to_value(&cfg.upstream).unwrap_or(serde_json::Value::Null),
        "upstream_pending" => {
            serde_json::to_value(&cfg.upstream_pending).unwrap_or(serde_json::Value::Null)
        }
        "upstream_import_tombstones" => {
            serde_json::to_value(&cfg.upstream_import_tombstones).unwrap_or(serde_json::Value::Null)
        }
        "protected_mcp_routes" => {
            serde_json::to_value(&cfg.protected_mcp_routes).unwrap_or(serde_json::Value::Null)
        }
        _ => serde_json::Value::Null,
    }
}

/// Patch the non-secret built-in upstream API preference without rewriting
/// unrelated TOML content.
///
/// This intentionally edits only `[services].built_in_upstream_apis_enabled`.
/// It preserves comments, unknown keys, and plugin-owned sections that the
/// full typed `LabConfig` serializer cannot round-trip.
pub fn patch_built_in_upstream_apis_enabled(path: &Path, enabled: bool) -> Result<LabConfig> {
    Ok(patch_config_scalars(
        path,
        &[ConfigScalarPatch::new(
            "services.built_in_upstream_apis_enabled",
            ConfigScalarValue::Bool(enabled),
        )],
    )?
    .config)
}

#[allow(dead_code)]
fn config_lock_path(path: &Path) -> PathBuf {
    let mut lock = path.to_path_buf();
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config.toml");
    lock.set_file_name(format!("{file_name}.lock"));
    lock
}

/// Names of the variables the process environment already carried when the
/// first `load_dotenv` ran. dotenvy never overrides an existing variable, so
/// these came from outside `.env` (a service manager, a container spec, the
/// shell) and win over the file for the lifetime of the process.
static PROCESS_ENV_KEYS_BEFORE_DOTENV: OnceLock<BTreeSet<String>> = OnceLock::new();

/// Whether `key` was set in the process environment before `.env` was loaded,
/// so an edit to `.env` cannot change its effective value. False until
/// `load_dotenv` has run.
#[must_use]
pub fn env_key_set_outside_dotenv(key: &str) -> bool {
    PROCESS_ENV_KEYS_BEFORE_DOTENV
        .get()
        .is_some_and(|keys| labby_runtime::helpers::environment_keys_contain(keys, key))
}

/// Let a fresh Labby child reload file-owned settings while preserving external
/// environment overrides. Does not mutate the parent process environment.
#[cfg(feature = "gateway")]
pub(crate) fn remove_dotenv_from_child_environment(command: &mut std::process::Command) {
    let Some(external_keys) = PROCESS_ENV_KEYS_BEFORE_DOTENV.get() else {
        return;
    };
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(|key| {
            !labby_runtime::helpers::environment_keys_contain(external_keys, key)
        }) {
            command.env_remove(key);
        }
    }
}

/// Keys the gateway must keep reading from the process environment rather
/// than the installation `.env`.
///
/// A service manager can pre-load the same `.env` into the process (systemd
/// `EnvironmentFile=`). A key whose inherited value equals the value in that
/// file came from the file, so it stays file-managed: a later edit to `.env`
/// reconnects the upstream on reload without a restart. A key whose inherited
/// value differs, or that the file does not hold, is a real external override
/// and stays authoritative until restart.
#[cfg(feature = "gateway")]
fn gateway_external_credential_keys(
    external_keys: &BTreeSet<String>,
    dotenv_paths: &[PathBuf],
    process_value: impl Fn(&str) -> Option<String>,
) -> BTreeSet<String> {
    // First occurrence wins, as in dotenv loading and credential resolution.
    let mut file_values: BTreeMap<String, String> = BTreeMap::new();
    for (key, value) in dotenv_paths
        .iter()
        .flat_map(|path| labby_runtime::dotenv::valid_assignments(path))
    {
        file_values.entry(key).or_insert(value);
    }
    external_keys
        .iter()
        .filter(|key| {
            file_values
                .get(key.as_str())
                .is_none_or(|file_value| process_value(key).as_ref() != Some(file_value))
        })
        .cloned()
        .collect()
}

/// Load `.env` files into the process environment.
///
/// Called after `load_toml()` and tracing init. Env vars loaded here
/// override config.toml values at the point of use (each consumer checks
/// env first, then falls back to config).
pub fn load_dotenv() -> Result<()> {
    // Names only, never values: the settings surface uses this to tell an
    // externally managed variable from one `.env` supplied.
    let external_keys = PROCESS_ENV_KEYS_BEFORE_DOTENV.get_or_init(|| {
        std::env::vars_os()
            .filter_map(|(key, _)| key.into_string().ok())
            .collect()
    });
    let dotenv_paths = paths::dotenv_candidates()?;
    #[cfg(feature = "gateway")]
    labby_gateway::upstream::auth::register_external_environment_keys(
        gateway_external_credential_keys(external_keys, &dotenv_paths, |key| {
            std::env::var(key).ok()
        }),
    );
    #[cfg(not(feature = "gateway"))]
    let _ = external_keys;
    // Candidates are ordered from authoritative installation state to the
    // implicit development fallback. dotenvy preserves values loaded by an
    // earlier candidate. An explicit LABBY_HOME excludes the CWD fallback.
    for env_path in dotenv_paths {
        if env_path.exists() {
            dotenvy::from_path(&env_path).map_err(|error| {
                anyhow::anyhow!(
                    "failed to load {}",
                    labby_runtime::dotenv::describe_file_error(&env_path, &error)
                )
            })?;
        }
    }

    Ok(())
}

const LOG_DIR_ENV: &str = "LABBY_LOG_DIR";
static STARTUP_LOG_DIR_OVERRIDE: OnceLock<Option<String>> = OnceLock::new();

/// Resolve `LABBY_LOG_DIR` for the log writer and keep the answer for
/// [`log_dir_override`].
///
/// Tracing starts before `.env` is loaded, so the writer peeks at that one key.
/// An existing process value hides the file, and a blank one means "not set".
/// Unreadable files are left for [`load_dotenv`] to report.
#[must_use]
pub fn resolve_startup_log_dir_override() -> Option<String> {
    STARTUP_LOG_DIR_OVERRIDE
        .get_or_init(|| {
            std::env::var(LOG_DIR_ENV)
                .ok()
                .or_else(|| {
                    paths::dotenv_candidates()
                        .ok()?
                        .iter()
                        .filter_map(|path| std::fs::read(path).ok())
                        .find_map(|bytes| first_dotenv_value(&bytes, LOG_DIR_ENV))
                })
                .filter(|dir| !dir.trim().is_empty())
        })
        .clone()
}

/// The `LABBY_LOG_DIR` this process writes its log to, for log readers.
///
/// Without a started writer (tests) this is the current environment value.
#[must_use]
pub fn log_dir_override() -> Option<String> {
    STARTUP_LOG_DIR_OVERRIDE.get().cloned().unwrap_or_else(|| {
        std::env::var(LOG_DIR_ENV)
            .ok()
            .filter(|dir| !dir.trim().is_empty())
    })
}

/// First value of `key`, as dotenv loading applies it: a leading byte-order
/// mark is skipped and nothing after a malformed line counts.
fn first_dotenv_value(bytes: &[u8], key: &str) -> Option<String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    dotenvy::from_read_iter(bytes)
        .map_while(Result::ok)
        .find_map(|(name, value)| (name == key).then_some(value))
}

/// Load `.env` + `config.toml` in a single call (convenience for tests).
#[allow(dead_code)]
pub fn load() -> Result<LabConfig> {
    let cfg = load_toml(&toml_candidates()?)?;
    load_dotenv()?;
    Ok(cfg)
}

/// Resolve the Code Mode `openapi` provider config from the parsed `[openapi]`
/// TOML section plus `OPENAPI_<LABEL>_*` env vars.
///
/// Non-secret fields come from TOML; credentials (`OPENAPI_<LABEL>_TOKEN` /
/// `OPENAPI_<LABEL>_API_KEY`) come from `env`. `base_url` is mandatory; reserved
/// or duplicate labels, a missing/invalid base_url, an invalid spec_url, and an
/// ambiguous spec source are all hard config errors that fail boot.
///
/// `env` is injected (rather than read from the process environment directly) so
/// tests stay hermetic. In production callers pass a `std::env::var`-backed closure.
#[cfg(feature = "gateway")]
pub fn load_openapi_provider_config(
    section: &OpenApiTomlSection,
    env: &dyn Fn(&str) -> Option<String>,
) -> std::result::Result<labby_openapi::OpenApiProviderConfig, ConfigError> {
    use labby_openapi::{OpenApiCredential, OpenApiProviderConfig, OpenApiSpecConfig, SpecSource};

    let mut specs = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in &section.specs {
        let label = raw.label.trim().to_string();
        // The wire dispatch key is `openapi::<label>.<operationId>`, split on the
        // first `.` (operationIds may themselves contain `.`). A label containing
        // `.`, `:`, or whitespace would misroute that split, so restrict labels to
        // an unambiguous charset. Also keeps the `OPENAPI_<LABEL>_*` credential
        // env-var lookup well-formed.
        if label.is_empty()
            || !label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(ConfigError::InvalidLabel { label });
        }
        if labby_openapi::RESERVED_NAMESPACES.contains(&label.as_str()) {
            return Err(ConfigError::ReservedLabel { label });
        }
        if !seen.insert(label.clone()) {
            return Err(ConfigError::DuplicateLabel { label });
        }
        let base_url: url::Url = raw
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ConfigError::MissingBaseUrl {
                label: label.clone(),
            })?
            .parse()
            .map_err(|_| ConfigError::InvalidBaseUrl {
                label: label.clone(),
            })?;

        let upper = label.to_uppercase();
        let credential = env(&format!("OPENAPI_{upper}_TOKEN"))
            .filter(|t| !t.is_empty())
            .map(OpenApiCredential::BearerToken)
            .or_else(|| {
                env(&format!("OPENAPI_{upper}_API_KEY"))
                    .filter(|k| !k.is_empty())
                    .map(|value| OpenApiCredential::ApiKey {
                        header: raw
                            .api_key_header
                            .clone()
                            .filter(|h| !h.trim().is_empty())
                            .unwrap_or_else(|| "X-API-Key".into()),
                        value,
                    })
            });
        let oauth_upstream = match raw.oauth_upstream.as_deref().map(str::trim) {
            Some("") => {
                return Err(ConfigError::InvalidOpenApiOauthUpstream {
                    label: label.clone(),
                });
            }
            Some(value) => Some(value.to_owned()),
            None => None,
        };
        if oauth_upstream.is_some() && credential.is_some() {
            return Err(ConfigError::ConflictingOpenApiAuth {
                label: label.clone(),
            });
        }

        let spec_source = match (
            raw.spec_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            raw.spec_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            (Some(u), None) => {
                SpecSource::Url(u.parse().map_err(|_| ConfigError::InvalidSpecUrl {
                    label: label.clone(),
                })?)
            }
            (None, Some(p)) => SpecSource::Path(p.into()),
            _ => {
                return Err(ConfigError::SpecSourceAmbiguous {
                    label: label.clone(),
                });
            }
        };

        specs.push(OpenApiSpecConfig {
            label,
            spec_source,
            base_url,
            allowed_operations: raw.allowed_operations.clone(),
            credential,
            oauth_upstream,
        });
    }
    Ok(OpenApiProviderConfig { specs })
}

/// A string value that redacts itself in `Debug` and `Display` output.
///
/// Use for secret env values (`API_KEY`, `TOKEN`, `PASSWORD`) so they
/// never leak through `Debug`-printing config structs or tracing fields.
#[allow(dead_code)]
#[derive(Clone, Deserialize, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    #[must_use]
    pub const fn new(value: String) -> Self {
        Self(value)
    }

    #[must_use]
    #[allow(dead_code)]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("***REDACTED***")
    }
}

/// Value from an instance env var — either plain text or a secret.
///
/// Always constructed programmatically via the private `scan_instances_from` helper; never
/// deserialized from JSON. `Deserialize` is intentionally omitted — `Secret`
/// serializes as `"***REDACTED***"` (a plain string), so an `#[serde(untagged)]`
/// impl would silently pick `Plain` for every value, bypassing redaction.
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize)]
pub enum InstanceValue {
    Plain(String),
    Redacted(Secret),
}

impl InstanceValue {
    #[must_use]
    #[allow(dead_code)]
    pub fn expose(&self) -> &str {
        match self {
            Self::Plain(s) => s,
            Self::Redacted(s) => s.expose(),
        }
    }
}

/// Suffixes that carry secret values and must be wrapped in [`Secret`].
#[allow(dead_code)]
const SECRET_SUFFIXES: &[&str] = &["API_KEY", "TOKEN", "PASSWORD"];

/// Parse multi-instance env vars for a given service prefix.
///
/// Returns a map from instance label (`"default"` or `"<label>"`) to the
/// set of `(suffix, value)` pairs. Example: for prefix `UNRAID`, env vars
/// `UNRAID_URL`, `UNRAID_API_KEY`, `UNRAID_NODE2_URL`, `UNRAID_NODE2_API_KEY`
/// yield two entries keyed `"default"` and `"node2"`.
///
/// Suffixes are matched longest-first to avoid collisions when a label
/// contains a shorter suffix as a substring.
#[must_use]
#[allow(dead_code)]
pub fn scan_instances(prefix: &str) -> HashMap<String, HashMap<String, InstanceValue>> {
    scan_instances_from(prefix, std::env::vars())
}

/// Inner implementation testable without mutating process env.
fn scan_instances_from(
    prefix: &str,
    vars: impl Iterator<Item = (String, String)>,
) -> HashMap<String, HashMap<String, InstanceValue>> {
    let mut out: HashMap<String, HashMap<String, InstanceValue>> = HashMap::new();

    let mut known_suffixes = ["URL", "API_KEY", "TOKEN", "USERNAME", "PASSWORD"];
    known_suffixes.sort_by_key(|s| std::cmp::Reverse(s.len()));

    let prefix_under = format!("{prefix}_");

    for (key, value) in vars {
        let Some(rest) = key.strip_prefix(&prefix_under) else {
            continue;
        };

        for suffix in &known_suffixes {
            let wrap = |v: String| {
                if SECRET_SUFFIXES.contains(suffix) {
                    InstanceValue::Redacted(Secret::new(v))
                } else {
                    InstanceValue::Plain(v)
                }
            };

            if rest == *suffix {
                out.entry("default".to_string())
                    .or_default()
                    .insert((*suffix).to_string(), wrap(value.clone()));
                break;
            }
            if let Some(label) = rest.strip_suffix(&format!("_{suffix}"))
                && !label.is_empty()
            {
                out.entry(label.to_ascii_lowercase())
                    .or_default()
                    .insert((*suffix).to_string(), wrap(value.clone()));
                break;
            }
        }
    }

    out
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn linear_mcp_upstream_takes_its_url_from_the_named_oauth_upstream() {
        let cfg: LabConfig = toml::from_str(
            r#"
[auth]
public_url = "https://labby.example"
provider = "linear"
linear_workspace_id = "2a5332a8-b7a7-465e-aaae-fc59f8e65566"
linear_mcp_upstream = "linear-qa"

[[upstream]]
name = "linear-qa"
url = "https://worker.example/mcp/linear"
oauth = { mode = "authorization_code_pkce", registration = { strategy = "dynamic" } }
"#,
        )
        .unwrap();
        let auth = resolve_auth_for_config(&cfg).unwrap();
        let mcp = auth.linear.unwrap().mcp.unwrap();
        assert_eq!(mcp.upstream, "linear-qa");
        assert_eq!(mcp.url.as_str(), "https://worker.example/mcp/linear");

        let mut missing = cfg.clone();
        missing.upstream[0].oauth = None;
        assert!(resolve_auth_for_config(&missing).is_err());
    }

    #[test]
    fn owned_section_typos_fail_while_foreign_top_level_extensions_survive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[mcp]\nporrt = 9876\n\n[external_extension]\nmode = \"custom\"\n",
        )
        .unwrap();

        let error = load_toml(std::slice::from_ref(&path)).unwrap_err();
        let detail = format!("{error:#}");
        assert!(detail.contains("porrt"), "{detail}");

        std::fs::write(&path, "[external_extension]\nmode = \"custom\"\n").unwrap();
        assert!(load_toml(&[path]).is_ok());
    }

    /// A container bind mount of a missing file leaves a directory at `.env`,
    /// and every read of a directory fails without reaching the end.
    #[cfg(all(unix, feature = "gateway"))]
    #[test]
    fn external_credential_scan_ends_when_the_env_path_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let env_path = dir.path().join(".env");
        std::fs::create_dir(&env_path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let external = BTreeSet::from(["EXAMPLE_TOKEN".to_string()]);
            let kept = gateway_external_credential_keys(&external, &[env_path], |_| None);
            tx.send(kept == external)
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(20)),
            Ok(true),
            "the scan must end and keep the external key"
        );
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn service_manager_preloaded_dotenv_keys_stay_file_managed() {
        let dir = tempfile::tempdir().unwrap();
        let env_path = dir.path().join(".env");
        std::fs::write(
            &env_path,
            "UPSTREAM_TOKEN=from-file\nOVERRIDDEN_TOKEN=from-file\nDUP_TOKEN=first\nDUP_TOKEN=second\n",
        )
        .unwrap();
        let external: BTreeSet<String> = [
            "UPSTREAM_TOKEN",
            "OVERRIDDEN_TOKEN",
            "ONLY_IN_PROCESS",
            "DUP_TOKEN",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let process = |key: &str| match key {
            // What systemd's EnvironmentFile= loaded from the same file.
            "UPSTREAM_TOKEN" => Some("from-file".to_string()),
            "OVERRIDDEN_TOKEN" => Some("from-operator".to_string()),
            "ONLY_IN_PROCESS" => Some("set-by-operator".to_string()),
            // Credential resolution reads the first occurrence, so a process
            // value matching only the later one is a real override.
            "DUP_TOKEN" => Some("second".to_string()),
            _ => None,
        };
        let kept = gateway_external_credential_keys(&external, &[env_path], process);
        let kept: Vec<&str> = kept.iter().map(String::as_str).collect();
        assert_eq!(kept, ["DUP_TOKEN", "ONLY_IN_PROCESS", "OVERRIDDEN_TOKEN"]);
    }

    #[test]
    fn broken_config_falls_back_to_the_last_good_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "upstream_request_timeout_ms = 120000\n").unwrap();
        remember_last_good_config(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(last_good_config_path(&path))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "last good copy must be private");
        }

        // A bad edit is refused and leaves the saved copy alone.
        std::fs::write(&path, "upstream_request_timeout_ms = 0\n").unwrap();
        assert!(remember_last_good_config(&path).is_err());
        assert!(load_toml(std::slice::from_ref(&path)).is_err());
        let fallback = load_last_good_config(&path).unwrap();
        assert_eq!(fallback.upstream_request_timeout_ms, Some(120_000));
    }

    #[test]
    fn load_errors_never_repeat_file_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for (raw, location) in [
            (
                "[[upstream]]\nname = \"a\"\nheaders = { X-Api-Key = \"unique-secret }\n",
                "line 3",
            ),
            ("[mcp]\nport = \"unique-secret\"\n", "`mcp.port`"),
            ("mcpp = 1\nother = \"unique-secret\n", "line 2"),
        ] {
            std::fs::write(&path, raw).unwrap();
            let load = load_toml(std::slice::from_ref(&path)).unwrap_err();
            let patch = patch_config_scalars_checked(
                &path,
                &[ConfigScalarPatch::new(
                    "log.filter",
                    ConfigScalarValue::String("info".into()),
                )],
                &[ExpectedConfigScalar::new(
                    "log.filter",
                    serde_json::Value::Null,
                )],
            )
            .unwrap_err();
            let reload = parse_snapshot(raw).unwrap_err();
            for error in [load, patch, reload] {
                // Every rendering, including the debug form with its causes.
                let rendered = format!("{error:#} {error:?}");
                assert!(!rendered.contains("unique-secret"), "{rendered}");
                assert!(rendered.contains(location), "{rendered}");
                assert!(rendered.contains("config.toml"), "{rendered}");
            }
        }
    }

    #[test]
    fn a_blank_config_beside_a_last_good_copy_is_a_failed_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let good = "upstream_request_timeout_ms = 120000\n";
        // Blank before anything was ever saved: an ordinary first run.
        std::fs::write(&path, "").unwrap();
        load_toml(std::slice::from_ref(&path)).unwrap();

        std::fs::write(&path, good).unwrap();
        remember_last_good_config(&path).unwrap();
        std::fs::write(&path, "\n").unwrap();
        assert!(load_toml(std::slice::from_ref(&path)).is_err());
        assert!(remember_last_good_config(&path).is_err());
        assert!(remember_last_good_text(&path, "").is_err());
        // No writer may build a new file from the blank one either.
        assert!(
            patch_config_scalars(
                &path,
                &[ConfigScalarPatch::new(
                    "mcp.port",
                    ConfigScalarValue::I64(1)
                )]
            )
            .is_err()
        );
        assert!(cli::change(&path, cli::Change::Clear).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "\n");
        assert_eq!(
            std::fs::read_to_string(last_good_config_path(&path)).unwrap(),
            good
        );

        // Removing the file, or leaving only a comment, does start over.
        std::fs::write(&path, "# start over\n").unwrap();
        load_toml(std::slice::from_ref(&path)).unwrap();
        std::fs::remove_file(&path).unwrap();
        load_toml(std::slice::from_ref(&path)).unwrap();
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn a_config_the_gateway_refuses_never_becomes_the_last_good_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let good = "upstream_request_timeout_ms = 120000\n";
        std::fs::write(&path, good).unwrap();
        remember_last_good_config(&path).unwrap();

        let refused = "[[upstream]]\nname = \"b\"\ntransport = \"stdio\"\ncommand = \"bash\"\nenabled = false\n";
        std::fs::write(&path, refused).unwrap();
        let config = load_toml(std::slice::from_ref(&path)).unwrap();
        assert!(validate_for_serve(&config).is_err());
        assert!(remember_last_good_config(&path).is_err());
        assert_eq!(
            std::fs::read_to_string(last_good_config_path(&path)).unwrap(),
            good
        );
        // A copy saved by an older release is not trusted blindly.
        std::fs::write(last_good_config_path(&path), refused).unwrap();
        assert!(load_last_good_config(&path).is_err());
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn retired_services_are_ignored_and_reported_while_unknown_ones_still_fail() {
        let registry = crate::registry::build_docs_registry();
        for retired in RETIRED_SERVICES {
            assert!(
                registry.service(retired).is_none(),
                "{retired} still exists"
            );
        }
        let route = |services: &str, enabled: bool| {
            format!(
                "[[protected_mcp_routes]]\nname = \"ops\"\nenabled = {enabled}\npublic_host = \"labby.example.invalid\"\npublic_path = \"/mcp/ops\"\nscopes = [\"lab\"]\n[protected_mcp_routes.target]\nkind = \"gateway_subset\"\nservices = {services}\n"
            )
        };
        let mut both = route("[\"fs\", \"gateway\", \"tasks\"]", true);
        both.push_str("[[loadouts]]\nname = \"old\"\nservices = [\"jobs\", \"gateway\"]\n");
        let config = parse_snapshot(&both).unwrap();
        validate_for_serve(&config).unwrap();
        let reported = retired_service_references(&config);
        assert_eq!(reported.len(), 2, "{reported:?}");
        assert!(reported[0].1.contains("`ops`") && reported[0].1.contains("`fs`, `tasks`"));
        assert!(reported[1].1.contains("`old`") && reported[1].1.contains("`jobs`"));
        assert!(!reported[0].1.contains("`gateway`"));

        // `skills` is no built-in service any more, but the MCP layer still reads
        // it from a route or Loadout. This is the Loadout docs/runtime/CONFIG.md shows.
        let mut skills = route("[\"skills\"]", true);
        skills.push_str("[[loadouts]]\nname = \"team-skills\"\nupstreams = []\nservices = [\"skills\"]\nexpose_skills = true\n");
        let skills = parse_snapshot(&skills).unwrap();
        validate_for_serve(&skills).unwrap();
        assert_eq!(retired_service_references(&skills), Vec::new());

        // Only retired names: the route starts and reaches no service.
        parse_snapshot(&route("[\"fs\"]", true)).unwrap();
        // A typo is still an error, and a disabled route is nobody's problem.
        assert!(parse_snapshot(&route("[\"gatewya\"]", true)).is_err());
        let disabled = parse_snapshot(&route("[\"fs\"]", false)).unwrap();
        assert_eq!(retired_service_references(&disabled), Vec::new());
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn settings_writes_to_gateway_sections_wait_for_a_running_gateway_change() {
        use labby_gateway::gateway::manager::with_config_mutation_lease;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[code_mode]\nmax_log_entries = 10\n").unwrap();
        let set = |key: &str, value: i64| {
            let path = path.clone();
            let key = key.to_owned();
            std::thread::spawn(move || {
                patch_config_scalars(
                    &path,
                    &[ConfigScalarPatch::new(key, ConfigScalarValue::I64(value))],
                )
                .unwrap()
            })
        };
        let gateway_owned = with_config_mutation_lease(&path, || {
            // The gateway change read the file; a setting of another section
            // saves at once, because the change re-reads those before writing.
            set("mcp.port", 9100).join().unwrap();
            let waiting = set("code_mode.max_log_bytes", 61_000);
            std::thread::sleep(Duration::from_millis(150));
            assert!(!waiting.is_finished());
            let raw = std::fs::read_to_string(&path).unwrap();
            assert!(raw.contains("9100") && !raw.contains("61000"), "{raw}");
            waiting
        })
        .unwrap();
        gateway_owned.join().unwrap();
        let saved = load_toml(std::slice::from_ref(&path)).unwrap();
        assert_eq!(saved.code_mode.max_log_bytes, 61_000);
        assert_eq!(saved.mcp.port, Some(9100));
    }

    #[test]
    fn startup_names_a_timeout_written_under_the_gateway_table() {
        let ignored = |raw: &str| {
            labby_runtime::gateway_config::ignored_config_keys::<LabConfig>(
                raw,
                OWNED_TOP_LEVEL_KEYS,
            )
        };
        let rendered = toml::to_string(&LabConfig::default()).expect("render defaults");
        assert_eq!(
            ignored(&rendered),
            Vec::<String>::new(),
            "every key Labby writes must be one it reads"
        );
        assert_eq!(
            ignored("upstream_request_timeout_ms = 300000\n[mcp]\nport = 8765\n"),
            Vec::<String>::new()
        );
        assert_eq!(
            ignored("[mcp]\nport = 8765\n\n[gateway]\nupstream_request_timeout_ms = 300000\n"),
            ["gateway.upstream_request_timeout_ms"]
        );
    }

    /// A gateway reload checks the file against the gateway's own slice, so a
    /// section only the full config reads must never count as retired there.
    #[test]
    fn sections_labby_reads_are_never_reported_as_removed() {
        #[derive(serde::Deserialize)]
        struct ReadsNothing {}

        let rendered = toml::to_string(&LabConfig::default()).expect("render defaults");
        let written = rendered.parse::<toml::Table>().expect("defaults parse");
        let names = written
            .keys()
            .map(String::as_str)
            .chain(OWNED_TOP_LEVEL_KEYS.iter().copied());
        for name in names {
            assert_eq!(
                labby_runtime::gateway_config::ignored_config_keys::<ReadsNothing>(
                    &format!("[{name}]\nanything = 1\n"),
                    &[],
                ),
                Vec::<String>::new(),
                "{name}"
            );
        }
        for name in LEGACY_VIRTUAL_SERVER_KEYS {
            assert_eq!(
                labby_runtime::gateway_config::ignored_config_keys::<LabConfig>(
                    &format!("[[{name}]]\nid = \"plex\"\n"),
                    OWNED_TOP_LEVEL_KEYS,
                ),
                [*name]
            );
        }
    }

    #[test]
    fn inherited_app_surface_sections_name_only_the_absent_tables() {
        // An existing config.toml written before Code Mode and the Labby MCP
        // Apps defaulted on inherits those defaults silently unless startup
        // names them. Only genuinely absent sections are reported.
        assert_eq!(
            inherited_app_surface_sections(""),
            vec!["code_mode", "mcp_apps"]
        );
        assert_eq!(
            inherited_app_surface_sections("[mcp]\nport = 8765\n"),
            vec!["code_mode", "mcp_apps"]
        );
        assert_eq!(
            inherited_app_surface_sections("[code_mode]\nenabled = false\n"),
            vec!["mcp_apps"]
        );
        assert_eq!(
            inherited_app_surface_sections(
                "[code_mode]\nenabled = true\n[mcp_apps]\nmanager = false\n"
            ),
            Vec::<&str>::new()
        );
        // Unparseable input is the loader's error to report, not this hint's.
        assert_eq!(
            inherited_app_surface_sections("mcp = \"bad"),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn top_level_scalar_typos_fail_but_named_extension_tables_survive() {
        for typo in ["mcpp = 1\n", "config_verzion = 1\n"] {
            let error = validate_top_level_extension_boundary(typo).unwrap_err();
            assert!(error.to_string().contains("unknown top-level scalar"));
        }
        validate_top_level_extension_boundary("[vendor.example]\nenabled = true\n").unwrap();
    }

    /// The shape an older release leaves behind: quarantined entries for
    /// services Labby dropped, and an empty active list.
    #[test]
    fn leftover_virtual_server_tables_do_not_block_startup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for active in [
            "virtual_servers = []\n",
            "[[virtual_servers]]\nid = \"plex\"\nservice = \"plex\"\nenabled = false\n",
            "[[virtual_servers]]\nid = \"gateway\"\nservice = \"gateway\"\nenabled = true\n[virtual_servers.surfaces]\ncli = true\napi = true\nmcp = true\n",
        ] {
            let raw = format!(
                "{active}\n[[quarantined_virtual_servers]]\nid = \"gateway\"\nservice = \"gateway\"\nenabled = false\n\n[mcp]\nport = 9876\n"
            );
            std::fs::write(&path, &raw).unwrap();
            let config = load_toml_from_paths(std::slice::from_ref(&path)).expect(active);
            assert_eq!(config.mcp.port, Some(9876), "{active}");
            parse_snapshot(&raw).expect(active);
        }
    }

    #[test]
    fn leftover_virtual_server_that_hid_a_builtin_blocks_startup() {
        for limit in [
            "enabled = false\n[virtual_servers.surfaces]\ncli = true\napi = true\nmcp = true\n",
            "enabled = true\n[virtual_servers.surfaces]\ncli = true\napi = true\n",
            "enabled = true\n[virtual_servers.surfaces]\ncli = true\napi = true\nmcp = true\n[virtual_servers.mcp_policy]\nallowed_actions = [\"gateway.list\"]\n",
        ] {
            let raw =
                format!("[[virtual_servers]]\nid = \"primary\"\nservice = \"gateway\"\n{limit}");
            let error = parse_snapshot(&raw).expect_err(limit).to_string();
            assert!(error.contains("`gateway`"), "{error}");
        }
    }

    #[test]
    fn leftover_dev_containers_table_does_not_block_startup() {
        let raw = "[dev_containers]\nenabled = true\n\n[mcp]\nport = 9876\n";
        validate_top_level_extension_boundary(raw).unwrap();
        let config: LabConfig = toml::from_str(raw).unwrap();
        config.validate().unwrap();
    }

    #[test]
    fn leftover_tailcat_table_does_not_block_startup() {
        let raw = "[tailcat]\nenabled = true\n\n[mcp]\nport = 9876\n";
        validate_top_level_extension_boundary(raw).unwrap();
        let config: LabConfig = toml::from_str(raw).unwrap();
        config.validate().unwrap();
    }

    #[test]
    fn missing_config_version_migrates_to_current_and_future_versions_fail() {
        let legacy: LabConfig = toml::from_str("[mcp]\nport = 9876\n").unwrap();
        assert_eq!(legacy.config_version, CURRENT_CONFIG_VERSION);
        legacy.validate().unwrap();

        for (raw, expected) in [
            (
                "config_version = 2\n",
                "config_version 2 was written by a newer Labby; this version reads 1",
            ),
            (
                "config_version = 0\n",
                "config_version 0 is unsupported; this version reads 1",
            ),
        ] {
            let config: LabConfig = toml::from_str(raw).unwrap();
            assert_eq!(config.validate().unwrap_err().to_string(), expected);
        }
    }

    #[test]
    fn an_unsupported_version_is_named_before_settings_this_build_does_not_know() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let expected = "config_version 2 was written by a newer Labby; this version reads 1";
        let entry = ConfigScalarPatch::new("log.filter", ConfigScalarValue::String("info".into()));
        let current = ExpectedConfigScalar::new("log.filter", serde_json::Value::Null);
        for unknown in [
            "new_setting = 1\n",
            "[proxy]\nnew_setting = 1\n",
            "[mcp]\nport = \"a new form\"\n",
        ] {
            let raw = format!("config_version = 2\n{unknown}");
            assert_eq!(parse_snapshot(&raw).unwrap_err().to_string(), expected);

            std::fs::write(&path, &raw).unwrap();
            let load = load_toml_from_paths(std::slice::from_ref(&path)).unwrap_err();
            let patch = patch_config_scalars(&path, std::slice::from_ref(&entry)).unwrap_err();
            let checked = patch_config_scalars_checked(
                &path,
                std::slice::from_ref(&entry),
                std::slice::from_ref(&current),
            )
            .unwrap_err();
            for (context, error) in [
                ("invalid config", load),
                ("invalid patched config", patch),
                ("invalid config", checked),
            ] {
                assert_eq!(
                    format!("{error:#}"),
                    format!("{context} {}: {expected}", path.display())
                );
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        }
    }

    #[test]
    fn a_version_that_is_not_a_number_labby_can_hold_keeps_the_parser_error() {
        for raw in [
            "config_version = \"2\"\n",
            "config_version = -1\n",
            "config_version = 4294967296\n",
        ] {
            let error = parse_snapshot(raw).unwrap_err().to_string();
            assert!(
                error.starts_with("Invalid config.toml: key `config_version` (line 1, column 18)"),
                "{raw}: {error}"
            );
        }
        // Only the top-level key is the schema version.
        parse_snapshot("[vendor]\nconfig_version = 2\n").unwrap();
        parse_snapshot("config_version = 1\n[mcp]\nport = 9876\n").unwrap();
    }

    #[test]
    fn section_errors_name_the_section_they_came_from() {
        for (raw, expected) in [
            (
                "[[skills.sources]]\nname = \"team\"\nurl = \"\"\n",
                "invalid [skills] configuration: source \"team\" has an invalid url",
            ),
            (
                "[file_stash]\npage_size = 0\n",
                "invalid [file_stash] configuration: limits must be positive and within their documented safety bounds",
            ),
            (
                "[proxy]\nshutdown_grace_ms = 0\n",
                "invalid proxy configuration: proxy shutdown_grace_ms=0 is invalid; expected 1..=60000",
            ),
        ] {
            let config: LabConfig = toml::from_str(raw).unwrap();
            assert_eq!(config.validate().unwrap_err().to_string(), expected);
        }
    }

    #[test]
    fn a_rejected_route_address_is_shown_without_its_credentials() {
        let mut config: LabConfig = toml::from_str(
            "[[protected_mcp_routes]]\nname = \"r\"\npublic_host = \"mcp.example.com\"\n\
             public_path = \"/r\"\n\
             backend_url = \"https://user:unique-pass@h.example/mcp?token=unique-token\"\n",
        )
        .unwrap();
        let error = config
            .normalize_protected_mcp_routes()
            .unwrap_err()
            .to_string();
        assert!(error.contains("'r' has invalid backend_url"), "{error}");
        assert!(error.contains("h.example/mcp"), "{error}");
        assert!(!error.contains("unique-"), "{error}");
    }

    /// The backends `[phoenix]` configured are gone; a file that still has the
    /// table, valid before or not, must load.
    #[test]
    fn retired_phoenix_table_still_loads() {
        for table in [
            "[phoenix]\nenabled = false\n",
            "[phoenix]\nenabled = true\ncommand = \"/usr/bin/codex\"\ncodex_home = \"/home/labby/.codex\"\nworkspace_root = \"/home/labby\"\nmodel = \"gpt-5.6-sol\"\n",
            "[phoenix]\nenabled = true\nprovider = \"openai_compatible\"\n",
        ] {
            parse_snapshot(table).unwrap();
        }
    }

    #[test]
    fn patching_legacy_config_persists_the_migrated_format_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[mcp]\nport = 8765\n").unwrap();

        patch_config_scalars(
            &path,
            &[ConfigScalarPatch::new(
                "mcp.port",
                ConfigScalarValue::I64(9876),
            )],
        )
        .unwrap();

        let persisted = std::fs::read_to_string(path).unwrap();
        assert!(persisted.contains("config_version = 1"), "{persisted}");
    }

    #[test]
    fn config_mutations_retain_only_the_ten_newest_backups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "config_version = 1\n[mcp]\nport = 8765\n").unwrap();
        for port in 8800..8815 {
            patch_config_scalars(
                &path,
                &[ConfigScalarPatch::new(
                    "mcp.port",
                    ConfigScalarValue::I64(port),
                )],
            )
            .unwrap();
        }

        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".toml.bak."))
            .count();
        assert_eq!(backups, 10);
    }

    #[test]
    fn committed_config_reports_post_commit_maintenance_failure_as_warning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "config_version = 1\n[mcp]\nport = 8765\n").unwrap();
        std::fs::write(
            dir.path().join(".labby-test-config-maintenance-failure"),
            b"inject",
        )
        .unwrap();

        let outcome = patch_config_scalars(
            &path,
            &[ConfigScalarPatch::new(
                "mcp.port",
                ConfigScalarValue::I64(9876),
            )],
        )
        .expect("durable commit must not be reported as failed");

        assert_eq!(outcome.config.mcp.port, Some(9876));
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("port = 9876")
        );
        assert!(
            outcome
                .maintenance_warning
                .as_deref()
                .is_some_and(|warning| warning.contains("configuration was committed"))
        );
        assert!(outcome.backup_path.is_some());
    }

    /// Auth resolution needs an absolute installation root. Supply it explicitly
    /// without reading HOME or changing the process environment.
    fn with_test_home(vars: impl IntoIterator<Item = (String, String)>) -> Vec<(String, String)> {
        // Resolution only constructs paths; it never creates or opens this root.
        // Use the platform's absolute temp directory instead of Unix-only syntax.
        let home = std::env::temp_dir().join("labby-config-test-home");
        assert!(
            home.is_absolute(),
            "the OAuth fixture HOME must be absolute"
        );
        let mut env = vec![(
            "HOME".to_string(),
            home.to_str().expect("UTF-8 fixture HOME").to_owned(),
        )];
        env.extend(vars);
        env
    }

    fn resolve_oauth_fixture(config: &AuthFileConfig) -> auth_config::AuthConfig {
        resolve_auth_with_env(
            Some(config),
            with_test_home([("LABBY_TOKEN_ENCRYPTION_KEY".to_string(), "11".repeat(32))]),
        )
        .expect("OAuth fixture should resolve")
    }

    /// `install_resolved_preferences` must pick up config.toml values when no
    /// overriding env var is set. This test does not touch process env, so
    /// it's safe under both nextest's per-process isolation and cargo test's
    /// threaded model, unlike a test that would need to mutate `std::env`.
    #[test]
    fn install_resolved_preferences_picks_up_config_toml_values() {
        let mut config = LabConfig::default();
        config.mcp.show_all = Some(true);
        config.api.dev_mode = Some(true);
        config.api.protected_mcp_connect_timeout_secs = Some(42);
        config.mcp.catalog_notification_timeout_ms = Some(2_500);
        config.code_mode.widget_callbacks = Some(true);
        config.output.symbols = Some("ascii".to_string());

        install_resolved_preferences(&config);

        assert!(resolved_show_all(), "mcp.show_all should resolve true");
        assert!(resolved_dev_mode(), "api.dev_mode should resolve true");
        assert!(
            resolved_widget_callbacks_enabled(),
            "code_mode.widget_callbacks should resolve true"
        );
        assert_eq!(resolved_symbols().as_deref(), Some("ascii"));
        assert_eq!(resolved_protected_mcp_connect_timeout_secs(), Some(42));
        assert_eq!(
            resolved_catalog_notification_timeout(),
            Duration::from_millis(2_500)
        );

        // Restore defaults so this test doesn't leak state into whichever
        // test the process/thread runs next (matches the existing
        // process_code_mode_enabled restore-after-test convention below).
        install_resolved_preferences(&LabConfig::default());
        assert!(!resolved_show_all());
        assert!(!resolved_dev_mode());
        assert!(!resolved_widget_callbacks_enabled());
        assert_eq!(resolved_symbols(), None);
        assert_eq!(resolved_protected_mcp_connect_timeout_secs(), None);
        assert_eq!(
            resolved_catalog_notification_timeout(),
            Duration::from_millis(DEFAULT_CATALOG_NOTIFICATION_TIMEOUT_MS)
        );
    }

    fn parse_normalized_config(toml: &str) -> LabConfig {
        let mut cfg: LabConfig = toml::from_str(toml).expect("parse");
        cfg.normalize_protected_mcp_routes().expect("normalize");
        cfg
    }

    #[test]
    fn agent_host_adapters_default_and_take_overrides() {
        let cfg = parse_normalized_config("");
        assert!(cfg.agent_host.claude.is_none() && cfg.agent_host.codex.is_none());
        let cfg = parse_normalized_config(
            "[agent_host.codex]\ncommand = \"node\"\nargs = [\"adapter.mjs\", \"acp\"]\n",
        );
        let codex = cfg.agent_host.codex.expect("codex launch");
        assert_eq!(codex.command, "node");
        assert_eq!(codex.args, ["adapter.mjs", "acp"]);
        assert!(codex.env.is_empty());
        assert!(cfg.agent_host.claude.is_none());
        assert!(
            toml::from_str::<LabConfig>("[agent_host.codex]\ncommand = \"x\"\nflags = []\n")
                .is_err()
        );
    }

    /// A gateway write renders the whole config, so agents by name must render.
    #[cfg(feature = "gateway")]
    #[test]
    fn a_gateway_write_keeps_other_acp_agents() {
        let raw = "[agent_host.codex]\ncommand = \"c\"\n\n[agent_host.zed-1]\ncommand = \"z\"\nargs = [\"a\"]\n[agent_host.zed-1.env]\nTOKEN = \"made-up\"\n\n[agent_host.agents]\ncommand = \"y\"\n";
        let cfg = parse_normalized_config(raw);
        assert_eq!(cfg.agent_host.agents.len(), 2);
        let again: LabConfig = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(again.agent_host.agents.len(), 2);
        assert_eq!(again.agent_host.codex, cfg.agent_host.codex);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, raw).unwrap();
        crate::dispatch::gateway::config_store::write_gateway_config(&path, &cfg).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("[agent_host.zed-1.env]"), "{after}");
    }

    #[test]
    fn agent_host_offers_acp_v2_only_when_told_to() {
        assert!(!parse_normalized_config("").agent_host.acp_v2);
        let cfg = parse_normalized_config(
            "[agent_host]\nacp_v2 = true\n[agent_host.happier]\ncommand = \"happier\"\n",
        );
        assert!(cfg.agent_host.acp_v2);
        assert_eq!(cfg.agent_host.agents.len(), 1);
        assert!(toml::from_str::<LabConfig>("[agent_host]\nacp_v2 = \"yes\"\n").is_err());
        // Left off, it is not written out.
        let written = toml::to_string(&AgentHostPreferences::default()).expect("serialize");
        assert!(!written.contains("acp_v2"), "{written}");
    }

    #[test]
    fn the_machines_login_is_open_to_nobody_until_told() {
        let unset = parse_normalized_config("").agent_host;
        assert_eq!(unset.machine_login_owners, Vec::<String>::new());
        let cfg = parse_normalized_config(
            "[agent_host]\nmachine_login_owners = [\"someone\"]\n[agent_host.happier]\ncommand = \"happier\"\n",
        );
        assert_eq!(cfg.agent_host.machine_login_owners, ["someone"]);
        assert_eq!(cfg.agent_host.agents.len(), 1);
    }

    #[test]
    fn agent_host_session_limits_default_and_take_overrides() {
        let limits = parse_normalized_config("").agent_host.limits();
        assert_eq!(limits.max_running_sessions, 100);
        assert_eq!(limits.storm_max_creations, 60);
        assert_eq!(limits.storm_window, Duration::from_mins(1));
        assert_eq!(limits.idle_timeout, Duration::from_mins(30));
        assert_eq!(limits.reap_interval, Duration::from_mins(5));

        let raw = "[agent_host]\nmax_running_sessions = 60\nmax_new_sessions_per_minute = 40\nidle_stop_minutes = 120\n[agent_host.happier]\ncommand = \"happier\"\n";
        let cfg = parse_normalized_config(raw);
        assert_eq!(cfg.agent_host.agents.len(), 1);
        let limits = cfg.agent_host.limits();
        assert_eq!(limits.max_running_sessions, 60);
        assert_eq!(limits.storm_max_creations, 40);
        assert_eq!(limits.idle_timeout, Duration::from_hours(2));
        assert_eq!(limits.reap_interval, Duration::from_mins(5));
        // They are written back as they were read, and not when left out.
        let again: LabConfig = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
        assert_eq!(again.agent_host.limits().max_running_sessions, 60);
        assert_eq!(again.agent_host.limits().storm_max_creations, 40);
        assert_eq!(
            again.agent_host.limits().idle_timeout,
            Duration::from_hours(2)
        );
        let written = toml::to_string(&AgentHostPreferences::default()).expect("serialize");
        assert_eq!(written, "");
    }

    #[test]
    fn a_short_idle_stop_is_checked_as_often() {
        let cfg = parse_normalized_config("[agent_host]\nidle_stop_minutes = 2\n");
        let limits = cfg.agent_host.limits();
        assert_eq!(limits.idle_timeout, Duration::from_mins(2));
        assert_eq!(limits.reap_interval, Duration::from_mins(2));
        assert_eq!(limits.terminal_timeout, Duration::from_mins(30));
    }

    #[test]
    fn agent_host_session_limits_refuse_values_that_are_no_limit() {
        for key in [
            "max_running_sessions",
            "max_new_sessions_per_minute",
            "idle_stop_minutes",
        ] {
            for bad in ["0", "-1", "1.5", "\"5\""] {
                let raw = format!("[agent_host]\n{key} = {bad}\n");
                assert!(toml::from_str::<LabConfig>(&raw).is_err(), "{raw}");
            }
        }
        let longest = parse_normalized_config("[agent_host]\nidle_stop_minutes = 4294967295\n");
        assert_eq!(
            longest.agent_host.limits().reap_interval,
            Duration::from_mins(5)
        );
        assert!(
            toml::from_str::<LabConfig>("[agent_host]\nidle_stop_minutes = 4294967296\n").is_err()
        );
    }

    #[test]
    fn agent_host_declares_other_acp_agents_by_name() {
        let cfg = parse_normalized_config(
            "[agent_host.happier]\nlabel = \"Happier\"\ncommand = \"happier\"\nargs = [\"acp\"]\n",
        );
        let (name, agent) = cfg.agent_host.agents.iter().next().expect("one agent");
        assert_eq!(name.as_str(), "happier");
        assert!(!name.has_accounts());
        assert_eq!(agent.label.as_deref(), Some("Happier"));
        assert_eq!(
            (agent.command.as_str(), agent.args.as_slice()),
            ("happier", &["acp".to_owned()][..])
        );
        // A bad name, a stray field or a table with no command is refused.
        for bad in [
            "[agent_host]\nenabled = true\n",
            "[agent_host.\"../x\"]\ncommand = \"x\"\n",
            "[agent_host.claude]\ncommand = \"x\"\nlabel = \"L\"\n",
            "[agent_host.Happier]\ncommand = \"x\"\n",
            "[agent_host.happier]\ncommand = \"x\"\nflags = []\n",
            "[agent_host.happier]\nlabel = \"x\"\n",
            "[agent_host.happier]\ncommand = \"\"\n",
            "[agent_host.happier]\ncommand = \"x\"\nlabel = \" \"\n",
            "[agent_host.codex]\ncommand = \" \"\n",
        ] {
            assert!(toml::from_str::<LabConfig>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn artifact_authority_urls_have_separate_config_contracts() {
        let cfg = parse_normalized_config(
            r#"
[[artifacts.sources]]
id = "primary"
kind = "depot"
endpoint = "https://depot.example/api/artifacts/exact"
control_plane_url = "https://depot.example"
pinned_addresses = ["8.8.8.8"]
bearer_token_env = "LABBY_DEPOT_TOKEN"
"#,
        );
        let source = &cfg.artifacts.sources[0];
        assert_eq!(source.endpoint, "https://depot.example/api/artifacts/exact");
        assert_eq!(
            source.control_plane_url.as_deref(),
            Some("https://depot.example")
        );
        assert_eq!(
            source.bearer_token_env.as_deref(),
            Some("LABBY_DEPOT_TOKEN")
        );
    }

    #[cfg(feature = "gateway")]
    fn openapi_section(toml: &str) -> OpenApiTomlSection {
        toml::from_str::<LabConfig>(toml).expect("parse").openapi
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn openapi_reserved_label_rejected() {
        let toml = r#"[[openapi.specs]]
label = "git"
base_url = "https://api.example.com"
spec_url = "https://api.example.com/openapi.json"
allowed_operations = ["getUser"]"#;
        let err = load_openapi_provider_config(&openapi_section(toml), &|_| None).unwrap_err();
        assert!(matches!(err, ConfigError::ReservedLabel { ref label } if label == "git"));
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn openapi_dotted_label_rejected() {
        // A label containing `.` would misroute the `openapi::<label>.<operationId>`
        // dispatch split — reject it at config load.
        let toml = r#"[[openapi.specs]]
label = "ven.dor"
base_url = "https://api.example.com"
spec_url = "https://api.example.com/openapi.json"
allowed_operations = ["getUser"]"#;
        let err = load_openapi_provider_config(&openapi_section(toml), &|_| None).unwrap_err();
        assert!(matches!(err, ConfigError::InvalidLabel { ref label } if label == "ven.dor"));
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn openapi_missing_base_url_rejected() {
        let toml = r#"[[openapi.specs]]
label = "vendor"
spec_url = "https://api.example.com/openapi.json"
allowed_operations = ["getUser"]"#;
        let err = load_openapi_provider_config(&openapi_section(toml), &|_| None).unwrap_err();
        assert!(matches!(err, ConfigError::MissingBaseUrl { .. }));
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn openapi_duplicate_label_rejected() {
        let toml = r#"[[openapi.specs]]
label = "vendor"
base_url = "https://api.example.com"
spec_url = "https://api.example.com/openapi.json"

[[openapi.specs]]
label = "vendor"
base_url = "https://api2.example.com"
spec_url = "https://api2.example.com/openapi.json""#;
        let err = load_openapi_provider_config(&openapi_section(toml), &|_| None).unwrap_err();
        assert!(matches!(err, ConfigError::DuplicateLabel { ref label } if label == "vendor"));
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn openapi_ambiguous_spec_source_rejected() {
        let toml = r#"[[openapi.specs]]
label = "vendor"
base_url = "https://api.example.com"
spec_url = "https://api.example.com/openapi.json"
spec_path = "/tmp/openapi.json""#;
        let err = load_openapi_provider_config(&openapi_section(toml), &|_| None).unwrap_err();
        assert!(matches!(err, ConfigError::SpecSourceAmbiguous { .. }));
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn openapi_credential_read_from_env_not_toml() {
        let toml = r#"[[openapi.specs]]
label = "vendor"
base_url = "https://api.example.com"
spec_url = "https://api.example.com/openapi.json"
allowed_operations = ["getUser"]"#;
        let env = |k: &str| (k == "OPENAPI_VENDOR_TOKEN").then(|| "tok-123".to_string());
        let cfg = load_openapi_provider_config(&openapi_section(toml), &env).unwrap();
        assert!(cfg.specs[0].credential.is_some());
        // Credential must NEVER round-trip through the TOML struct.
        assert!(!format!("{:?}", cfg.specs[0]).contains("tok-123"));
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn openapi_oauth_upstream_loads_without_static_secret() {
        let toml = r#"[[openapi.specs]]
label = "vendor"
base_url = "https://api.example.com"
spec_url = "https://api.example.com/openapi.json"
oauth_upstream = "vendor-oauth"
allowed_operations = ["getUser"]"#;
        let cfg = load_openapi_provider_config(&openapi_section(toml), &|_| None).unwrap();
        assert_eq!(cfg.specs[0].oauth_upstream.as_deref(), Some("vendor-oauth"));
        assert!(cfg.specs[0].credential.is_none());
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn openapi_oauth_upstream_rejects_blank_name() {
        let toml = r#"[[openapi.specs]]
label = "vendor"
base_url = "https://api.example.com"
spec_url = "https://api.example.com/openapi.json"
oauth_upstream = "   ""#;
        let err = load_openapi_provider_config(&openapi_section(toml), &|_| None).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::InvalidOpenApiOauthUpstream { ref label } if label == "vendor"
        ));
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn openapi_oauth_upstream_rejects_process_global_secret() {
        let toml = r#"[[openapi.specs]]
label = "vendor"
base_url = "https://api.example.com"
spec_url = "https://api.example.com/openapi.json"
oauth_upstream = "vendor-oauth""#;
        let env = |k: &str| (k == "OPENAPI_VENDOR_TOKEN").then(|| "must-not-win".to_string());
        let err = load_openapi_provider_config(&openapi_section(toml), &env).unwrap_err();
        assert!(matches!(
            err,
            ConfigError::ConflictingOpenApiAuth { ref label } if label == "vendor"
        ));
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn openapi_api_key_uses_configured_header() {
        let toml = r#"[[openapi.specs]]
label = "vendor"
base_url = "https://api.example.com"
spec_url = "https://api.example.com/openapi.json"
api_key_header = "X-Custom-Key""#;
        let env = |k: &str| (k == "OPENAPI_VENDOR_API_KEY").then(|| "sk-abc".to_string());
        let cfg = load_openapi_provider_config(&openapi_section(toml), &env).unwrap();
        match &cfg.specs[0].credential {
            Some(labby_openapi::OpenApiCredential::ApiKey { header, .. }) => {
                assert_eq!(header, "X-Custom-Key");
            }
            _ => panic!("expected ApiKey credential"),
        }
    }

    fn vars<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Iterator<Item = (String, String)> + 'a {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
    }

    #[test]
    fn service_preferences_default_enable_upstream_apis() {
        let cfg = toml::from_str::<LabConfig>("").expect("empty config should parse");
        assert!(cfg.services.built_in_upstream_apis_enabled);
    }

    #[test]
    fn service_preferences_can_disable_upstream_apis() {
        let cfg = toml::from_str::<LabConfig>(
            r"
            [services]
            built_in_upstream_apis_enabled = false
            ",
        )
        .expect("services config should parse");

        assert!(!cfg.services.built_in_upstream_apis_enabled);
    }

    #[test]
    fn patch_built_in_upstream_apis_preserves_comments_and_unknown_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"# operator note
[services]
# keep this comment
built_in_upstream_apis_enabled = true

[plugin_owned]
future = "keep"
"#,
        )
        .unwrap();

        let cfg = patch_built_in_upstream_apis_enabled(&path, false).unwrap();
        assert!(!cfg.services.built_in_upstream_apis_enabled);
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("# operator note"));
        assert!(raw.contains("# keep this comment"));
        assert!(raw.contains("[plugin_owned]"));
        assert!(raw.contains("future = \"keep\""));
        assert!(raw.contains("built_in_upstream_apis_enabled = false"));
    }

    #[test]
    fn patch_config_scalars_rejects_non_table_parent_without_mutating() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "mcp = \"bad\"\n").unwrap();
        let err = patch_config_scalars(
            &path,
            &[ConfigScalarPatch::new(
                "mcp.port",
                ConfigScalarValue::I64(8765),
            )],
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("not a table"),
            "unexpected error: {err:#}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mcp = \"bad\"\n");
    }

    #[test]
    fn patch_config_scalars_updates_inline_table_parent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "services = { built_in_upstream_apis_enabled = true }\n",
        )
        .unwrap();
        let outcome = patch_config_scalars(
            &path,
            &[ConfigScalarPatch::new(
                "services.built_in_upstream_apis_enabled",
                ConfigScalarValue::Bool(false),
            )],
        )
        .unwrap();
        assert!(!outcome.config.services.built_in_upstream_apis_enabled);
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("built_in_upstream_apis_enabled = false"));
    }

    #[test]
    fn patch_config_scalars_unsets_optional_instead_of_empty_string() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[mcp]\nport = 8765\n").unwrap();
        let outcome = patch_config_scalars(
            &path,
            &[ConfigScalarPatch::new(
                "mcp.port",
                ConfigScalarValue::UnsetOptional,
            )],
        )
        .unwrap();
        assert_eq!(outcome.config.mcp.port, None);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("port"));
    }

    #[test]
    fn patch_config_scalars_creates_backup_and_preserves_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# keep\n[mcp]\nhost = \"127.0.0.1\"\n").unwrap();
        let outcome = patch_config_scalars(
            &path,
            &[ConfigScalarPatch::new(
                "mcp.port",
                ConfigScalarValue::I64(8765),
            )],
        )
        .unwrap();
        let backup_path = outcome.backup_path.unwrap();
        assert!(backup_path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&backup_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(config_lock_path(&path))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600,
                "the persistent config lock must use the secret-file policy"
            );
        }
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("# keep"));
        assert!(raw.contains("port = 8765"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600,
                "the replacement must not preserve a group/world-readable source mode"
            );
        }
    }

    #[test]
    fn patch_config_scalars_skips_backup_and_write_for_noop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let raw = "[mcp]\nport = 8765\n";
        std::fs::write(&path, raw).unwrap();
        let outcome = patch_config_scalars(
            &path,
            &[ConfigScalarPatch::new(
                "mcp.port",
                ConfigScalarValue::I64(8765),
            )],
        )
        .unwrap();
        assert_eq!(outcome.backup_path, None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    }

    #[test]
    fn patch_config_scalars_checked_rejects_stale_expected_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let raw = "[mcp]\nport = 8765\n";
        std::fs::write(&path, raw).unwrap();
        let err = patch_config_scalars_checked(
            &path,
            &[ConfigScalarPatch::new(
                "mcp.port",
                ConfigScalarValue::I64(8766),
            )],
            &[ExpectedConfigScalar::new(
                "mcp.port",
                serde_json::json!(9000),
            )],
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("changed since it was loaded"),
            "unexpected error: {err:#}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    }

    fn auth_store_env(
        labby_home: Option<&Path>,
        home: &Path,
        extra: &[(&str, String)],
    ) -> Vec<(String, String)> {
        let mut env = vec![("HOME".to_string(), home.display().to_string())];
        if let Some(root) = labby_home {
            env.push(("LABBY_HOME".to_string(), root.display().to_string()));
        }
        env.extend(
            extra
                .iter()
                .map(|(key, value)| ((*key).to_string(), value.clone())),
        );
        env
    }

    fn canonical_root(path: &Path) -> PathBuf {
        crate::installation::InstallationPaths::from_root(path)
            .expect("test installation root")
            .root()
            .to_path_buf()
    }

    #[test]
    fn resolve_auth_places_auth_store_under_explicit_labby_home() {
        let dir = tempfile::tempdir().unwrap();
        let labby_home = dir.path().join("instance");
        let user_home = dir.path().join("user");

        let resolved =
            resolve_auth_with_env(None, auth_store_env(Some(&labby_home), &user_home, &[]))
                .expect("auth config resolves");

        let root = canonical_root(&labby_home);
        assert_eq!(resolved.sqlite_path, root.join("auth.db"));
        assert_eq!(resolved.key_path, root.join("auth-jwt.pem"));
    }

    #[test]
    fn resolve_auth_explicit_store_paths_override_labby_home() {
        let dir = tempfile::tempdir().unwrap();
        let labby_home = dir.path().join("instance");
        let user_home = dir.path().join("user");
        let sqlite = dir.path().join("elsewhere/auth.db");
        let key = dir.path().join("elsewhere/key.pem");

        let resolved = resolve_auth_with_env(
            None,
            auth_store_env(
                Some(&labby_home),
                &user_home,
                &[
                    ("LABBY_AUTH_SQLITE_PATH", sqlite.display().to_string()),
                    ("LABBY_AUTH_KEY_PATH", key.display().to_string()),
                ],
            ),
        )
        .expect("auth config resolves");

        assert_eq!(resolved.sqlite_path, sqlite);
        assert_eq!(resolved.key_path, key);
    }

    #[test]
    fn resolve_auth_without_labby_home_uses_user_home_installation() {
        let dir = tempfile::tempdir().unwrap();
        let user_home = dir.path().join("user");

        let resolved = resolve_auth_with_env(None, auth_store_env(None, &user_home, &[]))
            .expect("auth config resolves");

        let root = canonical_root(&user_home.join(".labby"));
        assert_eq!(resolved.sqlite_path, root.join("auth.db"));
        assert_eq!(resolved.key_path, root.join("auth-jwt.pem"));
    }

    #[test]
    fn resolve_auth_rejects_relative_labby_home() {
        let dir = tempfile::tempdir().unwrap();
        let error = resolve_auth_with_env(
            None,
            auth_store_env(Some(Path::new("relative/home")), dir.path(), &[]),
        )
        .expect_err("relative LABBY_HOME must not fall back to the user home");
        assert!(
            format!("{error:#}").contains("LABBY_HOME"),
            "unexpected error: {error:#}"
        );
    }

    /// The context names the variable the root actually came from and carries
    /// the typed cause in its own message, because surfaces that print only
    /// `to_string()` otherwise show an unactionable one-liner.
    #[test]
    fn resolve_auth_root_errors_name_the_variable_and_the_cause() {
        let dir = tempfile::tempdir().unwrap();
        let explicit = resolve_auth_with_env(
            None,
            auth_store_env(Some(Path::new("relative/home")), dir.path(), &[]),
        )
        .expect_err("relative LABBY_HOME is not a usable installation root");
        let message = explicit.to_string();
        assert!(message.contains("LABBY_HOME"), "{message}");
        assert!(message.contains("must be absolute"), "{message}");

        #[cfg(unix)]
        {
            let home = dir.path().join("symlinked-home");
            std::fs::create_dir(&home).unwrap();
            std::os::unix::fs::symlink(dir.path(), home.join(".labby")).unwrap();
            let implicit = resolve_auth_with_env(None, auth_store_env(None, &home, &[]))
                .expect_err("a symlinked default root is not a usable installation root");
            let message = implicit.to_string();
            assert!(message.contains("$HOME/.labby"), "{message}");
            assert!(!message.contains("explicit LABBY_HOME"), "{message}");
            assert!(message.contains("secure directory"), "{message}");
        }
    }

    /// An upgrade that starts using LABBY_HOME leaves the previously issued
    /// OAuth tokens and registered clients in `$HOME/.labby`. Labby never
    /// moves them, so it must at least say so.
    #[test]
    fn legacy_auth_store_is_reported_when_the_resolved_store_is_absent() {
        let fixture_directory = tempfile::tempdir().expect("temporary legacy fixture parent");
        let raw_installation_root = fixture_directory
            .path()
            .join("unused")
            .join("..")
            .join("relocated");
        let installation_root =
            crate::installation::InstallationPaths::from_root(&raw_installation_root)
                .expect("native canonical installation root")
                .root()
                .to_path_buf();
        let home = fixture_directory.path().join("operator");
        let vars = |labby_home: Option<&Path>, home: &Path| {
            let labby_home = labby_home.map(|path| path.as_os_str().to_owned());
            let home = home.as_os_str().to_owned();
            move |name: &str| match name {
                "LABBY_HOME" => labby_home.clone(),
                "HOME" => Some(home.clone()),
                _ => None,
            }
        };
        let legacy = home.join(".labby").join("auth.db");
        let legacy_key = home.join(".labby").join("auth-jwt.pem");
        // Auth defaults use the resolver's canonical root, including native Windows prefixes.
        let resolved = installation_root.join("auth.db");
        let resolved_key = installation_root.join("auth-jwt.pem");
        let legacy_files = |path: &Path| path == legacy || path == legacy_key;

        let notice = legacy_auth_store_with(
            &resolved,
            &resolved_key,
            vars(Some(&raw_installation_root), &home),
            legacy_files,
        )
        .expect("a legacy store this installation no longer reads");
        assert_eq!(notice.legacy, legacy);
        assert_eq!(notice.resolved, resolved);
        assert_eq!(notice.legacy_key, legacy_key);
        assert_eq!(notice.resolved_key, resolved_key);
        assert!(notice.legacy_key_exists);
        let message = notice.message().replace('\\', "/");
        assert!(
            message.contains(&resolved.display().to_string().replace('\\', "/")),
            "{message}"
        );
        assert!(
            message.contains(&legacy.display().to_string().replace('\\', "/")),
            "{message}"
        );
        assert!(message.contains("LABBY_AUTH_SQLITE_PATH"), "{message}");

        // Nothing to report: no explicit root, an already-populated resolved
        // store, or no legacy store at all.
        assert_eq!(
            legacy_auth_store_with(&legacy, &legacy_key, vars(None, &home), legacy_files),
            None
        );
        assert_eq!(
            legacy_auth_store_with(
                &resolved,
                &resolved_key,
                vars(Some(&raw_installation_root), &home),
                |_| true
            ),
            None
        );
        assert_eq!(
            legacy_auth_store_with(
                &resolved,
                &resolved_key,
                vars(Some(&raw_installation_root), &home),
                |_| false
            ),
            None
        );

        // Explicit auth-store overrides carry no evidence that changing the
        // installation root stranded the legacy defaults.
        assert_eq!(
            legacy_auth_store_with(
                &fixture_directory.path().join("custom").join("auth.sqlite"),
                &resolved_key,
                vars(Some(&raw_installation_root), &home),
                legacy_files,
            ),
            None
        );
        assert_eq!(
            legacy_auth_store_with(
                &resolved,
                &fixture_directory.path().join("custom").join("signing.pem"),
                vars(Some(&raw_installation_root), &home),
                legacy_files,
            ),
            None
        );

        let missing_key_notice = legacy_auth_store_with(
            &resolved,
            &resolved_key,
            vars(Some(&raw_installation_root), &home),
            |path| path == legacy,
        )
        .expect("the legacy database is still actionable without a key");
        assert!(!missing_key_notice.legacy_key_exists);
        let message = missing_key_notice.message();
        assert!(message.contains("was not found"), "{message}");
        assert!(
            !message.contains(&format!("Move {} and", legacy.display())),
            "{message}"
        );

        let directory = tempfile::tempdir().expect("temporary installation parent");
        let raw_root = directory.path().join("unused").join("..").join("labby");
        let canonical_root = crate::installation::InstallationPaths::from_root(&raw_root)
            .expect("normalized installation root")
            .root()
            .to_path_buf();
        let normalized_notice = legacy_auth_store_with(
            &canonical_root.join("auth.db"),
            &canonical_root.join("auth-jwt.pem"),
            vars(Some(&raw_root), &home),
            legacy_files,
        );
        assert!(
            normalized_notice.is_some(),
            "normalized LABBY_HOME must retain the warning"
        );
    }

    /// Without any home variable there is no installation root, and falling
    /// back to labby-auth's CWD-relative `.labby` would write the OAuth store
    /// wherever the process happened to start.
    #[test]
    fn resolve_auth_requires_an_installation_root() {
        let error = resolve_auth_with_env(None, Vec::new())
            .expect_err("an unresolvable installation root is an error");
        let message = error.to_string();
        assert!(message.contains("LABBY_HOME"), "{message}");
        assert!(message.contains("HOME"), "{message}");
    }

    #[test]
    fn resolve_auth_reads_ttls_from_config_toml_fields() {
        let cfg = AuthFileConfig {
            mode: Some("oauth".to_string()),
            public_url: Some("https://lab.example.com".to_string()),
            sqlite_path: None,
            key_path: None,
            enable_dynamic_registration: None,
            bootstrap_secret: Some("bootstrap".to_string()),
            allowed_client_redirect_uris: Some(vec![
                "https://callback.example.com/callback/*".to_string(),
            ]),
            allowed_email_domains: None,
            viewer_email_domains: None,
            personal_oauth_return_origins: None,
            viewer_project_id: None,
            provider: None,
            linear_client_id: None,
            linear_workspace_id: None,
            linear_mcp_upstream: None,
            oidc_issuer_url: None,
            oidc_client_id: None,
            authelia_issuer_url: None,
            authelia_client_id: None,
            authelia_client_secret: None,
            authelia_trusted_private_origin: None,
            authelia_ca_certificate_path: None,
            google_client_id: Some("client-id".to_string()),
            google_client_secret: Some("client-secret".to_string()),
            google_callback_path: Some("/auth/google/callback".to_string()),
            google_scopes: Some(vec!["openid".to_string(), "email".to_string()]),
            access_token_ttl_secs: Some(120),
            refresh_token_ttl_secs: Some(3600),
            auth_code_ttl_secs: Some(45),
            admin_email: Some("admin@example.com".to_string()),
            register_requests_per_minute: Some(5),
            authorize_requests_per_minute: Some(15),
            token_requests_per_minute: Some(25),
            machine_clients: None,
            enterprise_issuers: None,
            max_pending_oauth_states: Some(256),
            codex_issuer_compatibility: Some(true),
        };

        let resolved = resolve_oauth_fixture(&cfg);
        assert_eq!(resolved.access_token_ttl.as_secs(), 120);
        assert_eq!(resolved.refresh_token_ttl.as_secs(), 3600);
        assert_eq!(resolved.auth_code_ttl.as_secs(), 45);
        assert_eq!(
            resolved.allowed_client_redirect_uris,
            vec!["https://callback.example.com/callback/*".to_string()]
        );
        assert_eq!(resolved.register_requests_per_minute, 5);
        assert_eq!(resolved.authorize_requests_per_minute, 15);
        assert_eq!(resolved.token_requests_per_minute, 25);
        assert_eq!(resolved.max_pending_oauth_states, 256);
        assert!(resolved.codex_issuer_compatibility);
    }

    fn minimal_oauth_file_config() -> AuthFileConfig {
        AuthFileConfig {
            mode: Some("oauth".to_string()),
            public_url: Some("https://lab.example.com".to_string()),
            bootstrap_secret: Some("bootstrap".to_string()),
            google_client_id: Some("client-id".to_string()),
            google_client_secret: Some("client-secret".to_string()),
            admin_email: Some("admin@example.com".to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn oauth_product_enables_dynamic_registration_by_default() {
        let resolved = resolve_oauth_fixture(&minimal_oauth_file_config());
        assert!(resolved.enable_dynamic_registration);
    }

    #[test]
    fn oauth_product_allows_explicit_dynamic_registration_disable() {
        let cfg = minimal_oauth_file_config();
        let resolved = resolve_auth_with_env(
            Some(&cfg),
            with_test_home([
                (
                    "LABBY_AUTH_ENABLE_DYNAMIC_REGISTRATION".into(),
                    "false".into(),
                ),
                (
                    "LABBY_TOKEN_ENCRYPTION_KEY".into(),
                    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f".into(),
                ),
            ]),
        )
        .unwrap();
        assert!(!resolved.enable_dynamic_registration);
    }

    #[test]
    fn oauth_product_environment_overrides_file_registration_policy() {
        let cfg = AuthFileConfig {
            enable_dynamic_registration: Some(false),
            ..minimal_oauth_file_config()
        };
        assert!(!resolve_oauth_fixture(&cfg).enable_dynamic_registration);
        let resolved = resolve_auth_with_env(
            Some(&cfg),
            with_test_home([
                (
                    "LABBY_AUTH_ENABLE_DYNAMIC_REGISTRATION".into(),
                    "true".into(),
                ),
                (
                    "LABBY_TOKEN_ENCRYPTION_KEY".into(),
                    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f".into(),
                ),
            ]),
        )
        .unwrap();
        assert!(resolved.enable_dynamic_registration);
    }

    #[test]
    fn oauth_product_rejects_invalid_dynamic_registration_policy() {
        let error = resolve_auth_with_env(
            Some(&minimal_oauth_file_config()),
            [(
                "LABBY_AUTH_ENABLE_DYNAMIC_REGISTRATION".into(),
                "maybe".into(),
            )],
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("LABBY_AUTH_ENABLE_DYNAMIC_REGISTRATION")
        );
    }

    #[test]
    fn resolve_auth_accepts_authelia_only_file_configuration() {
        let cfg = AuthFileConfig {
            mode: Some("oauth".into()),
            public_url: Some("https://lab.example.com/base".into()),
            provider: Some("authelia".into()),
            authelia_issuer_url: Some("https://auth.example.com/application/o/labby".into()),
            authelia_client_id: Some("labby".into()),
            authelia_client_secret: Some("secret".into()),
            authelia_ca_certificate_path: Some("/etc/labby/authelia-ca.pem".into()),
            admin_email: Some("admin@example.com".into()),
            ..Default::default()
        };
        let resolved = resolve_auth_with_env(
            Some(&cfg),
            with_test_home([(
                "LABBY_TOKEN_ENCRYPTION_KEY".into(),
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f".into(),
            )]),
        )
        .unwrap();
        assert_eq!(
            resolved.inbound_provider,
            Some(auth_config::InboundProviderKind::Authelia)
        );
        assert_eq!(
            resolved.authelia.unwrap().ca_certificate_path,
            Some(PathBuf::from("/etc/labby/authelia-ca.pem"))
        );
        assert_eq!(resolved.google.client_id, "");
    }

    #[test]
    fn resolve_auth_authelia_environment_overrides_file_configuration() {
        let cfg = AuthFileConfig {
            mode: Some("oauth".into()),
            public_url: Some("https://lab.example.com".into()),
            provider: Some("google".into()),
            google_client_id: Some("legacy".into()),
            google_client_secret: Some("legacy-secret".into()),
            admin_email: Some("admin@example.com".into()),
            ..Default::default()
        };
        let resolved = resolve_auth_with_env(
            Some(&cfg),
            with_test_home([
                ("LABBY_AUTH_PROVIDER".into(), "authelia".into()),
                (
                    "LABBY_AUTHELIA_ISSUER_URL".into(),
                    "https://auth.example.com/application/o/labby".into(),
                ),
                ("LABBY_AUTHELIA_CLIENT_ID".into(), "labby".into()),
                (
                    "LABBY_AUTHELIA_CLIENT_SECRET".into(),
                    "authelia-secret".into(),
                ),
                (
                    "LABBY_AUTHELIA_CA_CERT_PATH".into(),
                    "/run/secrets/authelia-ca.pem".into(),
                ),
                (
                    "LABBY_TOKEN_ENCRYPTION_KEY".into(),
                    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f".into(),
                ),
            ]),
        )
        .unwrap();
        assert_eq!(
            resolved.inbound_provider,
            Some(auth_config::InboundProviderKind::Authelia)
        );
        let authelia = resolved.authelia.unwrap();
        assert_eq!(authelia.client_id, "labby");
        assert_eq!(
            authelia.ca_certificate_path,
            Some(PathBuf::from("/run/secrets/authelia-ca.pem"))
        );
    }

    /// Settings left over from the previous login must not make the selected
    /// one ambiguous, in either direction.
    #[test]
    fn resolve_auth_selects_the_oidc_login_and_ignores_the_other_providers() {
        let cfg = AuthFileConfig {
            mode: Some("oauth".into()),
            public_url: Some("https://lab.example.com".into()),
            provider: Some("oidc".into()),
            oidc_issuer_url: Some("https://login.example.com".into()),
            oidc_client_id: Some("labby".into()),
            linear_client_id: Some("old-linear".into()),
            linear_workspace_id: Some("2a5332a8-b7a7-465e-aaae-fc59f8e65566".into()),
            authelia_client_id: Some("old-authelia".into()),
            google_client_id: Some("old-google".into()),
            google_client_secret: Some("old-secret".into()),
            allowed_email_domains: Some(vec!["example.com".into()]),
            admin_email: Some("admin@example.com".into()),
            ..Default::default()
        };
        let resolve = |env: Vec<(String, String)>| {
            let mut vars = vec![(
                "LABBY_TOKEN_ENCRYPTION_KEY".to_string(),
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f".to_string(),
            )];
            vars.extend(env);
            resolve_auth_with_env(Some(&cfg), with_test_home(vars)).unwrap()
        };
        let selected = resolve(Vec::new());
        assert_eq!(
            selected.selected_inbound_provider().unwrap().kind(),
            auth_config::InboundProviderKind::Oidc
        );
        assert_eq!(selected.oidc.unwrap().client_id, "labby");
        assert_eq!(selected.allowed_email_domains, ["example.com"]);

        let overridden = resolve(vec![("LABBY_OIDC_CLIENT_ID".into(), "from-env".into())]);
        assert_eq!(overridden.oidc.unwrap().client_id, "from-env");

        let google = resolve(vec![("LABBY_AUTH_PROVIDER".into(), "google".into())]);
        assert_eq!(google.oidc, None);
        assert_eq!(google.google.client_id, "old-google");
    }

    /// Setup clears a provider that is no longer used by this list, so a
    /// documented setting that is missing here would be left behind.
    #[test]
    fn provider_settings_hold_every_documented_variable_of_each_provider() {
        let reference = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/generated/env-reference.md"),
        )
        .expect("generated environment reference");
        for provider in auth_config::InboundProviderKind::ALL {
            let prefix = format!("LABBY_{}_", provider.as_str().to_ascii_uppercase());
            let documented: std::collections::BTreeSet<&str> = reference
                .split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
                .filter(|word| word.starts_with(&prefix))
                .collect();
            assert!(!documented.is_empty(), "{prefix}* is documented");
            for key in documented {
                assert!(
                    provider_settings(provider).contains(&key),
                    "{key} is a setting of {}",
                    provider.as_str()
                );
            }
        }
    }

    #[test]
    fn doctor_projection_uses_resolved_file_only_authelia_provider() {
        let cfg = AuthFileConfig {
            mode: Some("oauth".into()),
            public_url: Some("https://lab.example.com".into()),
            provider: Some("authelia".into()),
            authelia_issuer_url: Some("https://auth.example.com/application/o/labby".into()),
            authelia_client_id: Some("labby".into()),
            authelia_client_secret: Some("secret".into()),
            admin_email: Some("admin@example.com".into()),
            ..Default::default()
        };
        let resolved = resolve_auth_with_env(
            Some(&cfg),
            with_test_home([(
                "LABBY_TOKEN_ENCRYPTION_KEY".into(),
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f".into(),
            )]),
        )
        .unwrap();
        let findings = crate::dispatch::doctor::run_auth_checks_with_config(Some(&resolved));
        let provider = findings
            .iter()
            .find(|finding| finding.check == "auth:provider")
            .unwrap();
        assert!(matches!(
            provider.severity,
            crate::dispatch::doctor::Severity::Ok
        ));
        assert!(provider.message.contains("authelia"));
        assert!(
            !findings
                .iter()
                .any(|finding| finding.check.starts_with("auth:google-")
                    && matches!(finding.severity, crate::dispatch::doctor::Severity::Fail))
        );
    }

    #[test]
    fn resolve_auth_reads_allowed_email_domains_from_config_toml() {
        let mut cfg = minimal_oauth_file_config();
        cfg.allowed_email_domains = Some(vec![
            "Lime-Technology.com".to_string(),
            "@example.org".to_string(),
        ]);

        let resolved = resolve_oauth_fixture(&cfg);

        // Normalized to lowercase with any leading `@` stripped, so operators can
        // write either `example.org` or `@example.org`.
        assert_eq!(
            resolved.allowed_email_domains,
            vec!["lime-technology.com".to_string(), "example.org".to_string()]
        );
    }

    #[test]
    fn resolve_auth_defaults_allowed_email_domains_to_empty() {
        let resolved = resolve_oauth_fixture(&minimal_oauth_file_config());
        assert_eq!(resolved.allowed_email_domains, Vec::<String>::new());
    }

    #[test]
    fn viewer_domain_policy_requires_an_explicit_host_project() {
        let mut cfg = minimal_oauth_file_config();
        cfg.viewer_email_domains = Some(vec!["example.org".into()]);
        let error = resolve_auth_with_env(
            Some(&cfg),
            with_test_home([("LABBY_TOKEN_ENCRYPTION_KEY".into(), "11".repeat(32))]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("auth.viewer_project_id"));
        cfg.viewer_project_id = Some(" bootstrap-default ".into());
        let error = resolve_auth_with_env(
            Some(&cfg),
            with_test_home([("LABBY_TOKEN_ENCRYPTION_KEY".into(), "11".repeat(32))]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("auth.viewer_project_id"));
        cfg.viewer_project_id = Some("bootstrap-default".into());
        let resolved = resolve_oauth_fixture(&cfg);
        assert_eq!(resolved.viewer_email_domains, vec!["example.org"]);
    }

    #[test]
    fn viewer_domains_env_overrides_file_but_cannot_supply_project() {
        let mut cfg = minimal_oauth_file_config();
        cfg.viewer_email_domains = Some(vec!["old.example".into()]);
        cfg.viewer_project_id = Some("bootstrap-default".into());
        let resolved = resolve_auth_with_env(
            Some(&cfg),
            with_test_home([
                (
                    "LABBY_AUTH_VIEWER_EMAIL_DOMAINS".into(),
                    "new.example".into(),
                ),
                ("LABBY_TOKEN_ENCRYPTION_KEY".into(), "11".repeat(32)),
            ]),
        )
        .unwrap();
        assert_eq!(resolved.viewer_email_domains, vec!["new.example"]);
        cfg.viewer_project_id = None;
        let error = resolve_auth_with_env(
            Some(&cfg),
            with_test_home([
                (
                    "LABBY_AUTH_VIEWER_PROJECT_ID".into(),
                    "bootstrap-default".into(),
                ),
                ("LABBY_TOKEN_ENCRYPTION_KEY".into(), "11".repeat(32)),
            ]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("auth.viewer_project_id"));
    }

    #[test]
    fn viewer_policy_is_default_off() {
        let resolved = resolve_oauth_fixture(&minimal_oauth_file_config());
        assert_eq!(resolved.viewer_email_domains, Vec::<String>::new());
    }

    #[test]
    fn resolve_auth_preserves_structured_machine_and_enterprise_configuration() {
        let machine = auth_config::MachineClientConfig {
            client_id: "ci-agent".to_string(),
            client_secret: Some("secret".to_string()),
            jwks: None,
            scopes: vec!["lab".to_string()],
            resources: vec!["https://lab.example.com/mcp".to_string()],
        };
        let issuer = auth_config::EnterpriseIssuerConfig {
            issuer: "https://idp.example.com".to_string(),
            jwks_uri: Some("https://idp.example.com/jwks".parse().unwrap()),
            jwks: None,
            allowed_client_ids: vec!["ci-agent".to_string()],
        };
        let cfg = AuthFileConfig {
            mode: Some("oauth".to_string()),
            public_url: Some("https://lab.example.com".to_string()),
            google_client_id: Some("google-client".to_string()),
            google_client_secret: Some("google-secret".to_string()),
            admin_email: Some("admin@example.com".to_string()),
            machine_clients: Some(vec![machine.clone()]),
            enterprise_issuers: Some(vec![issuer.clone()]),
            ..AuthFileConfig::default()
        };

        let resolved = resolve_oauth_fixture(&cfg);
        assert_eq!(resolved.machine_clients, vec![machine]);
        assert_eq!(resolved.enterprise_issuers, vec![issuer]);
    }

    #[test]
    fn resolve_auth_uses_curated_client_redirects_by_default() {
        let cfg = AuthFileConfig {
            mode: Some("oauth".to_string()),
            public_url: Some("https://lab.example.com".to_string()),
            google_client_id: Some("client-id".to_string()),
            google_client_secret: Some("client-secret".to_string()),
            admin_email: Some("admin@example.com".to_string()),
            ..AuthFileConfig::default()
        };

        let resolved = resolve_oauth_fixture(&cfg);

        assert_eq!(
            resolved.allowed_client_redirect_uris,
            vec![
                "https://antigravity.google/oauth-callback".to_string(),
                "https://chatgpt.com/aip/plugin-callback".to_string(),
                "https://chat.openai.com/aip/plugin-callback".to_string(),
                "https://chatgpt.com/connector/oauth/*".to_string(),
                "https://chatgpt.com/connector_platform_oauth_redirect".to_string(),
                "https://claude.ai/api/mcp/auth_callback".to_string(),
                "https://claude.com/api/mcp/auth_callback".to_string(),
            ]
        );
    }

    #[test]
    fn resolve_auth_explicit_empty_redirects_disable_product_defaults() {
        let cfg = AuthFileConfig {
            mode: Some("oauth".to_string()),
            public_url: Some("https://lab.example.com".to_string()),
            google_client_id: Some("client-id".to_string()),
            google_client_secret: Some("client-secret".to_string()),
            admin_email: Some("admin@example.com".to_string()),
            allowed_client_redirect_uris: Some(Vec::new()),
            ..AuthFileConfig::default()
        };

        let resolved = resolve_oauth_fixture(&cfg);

        assert_eq!(resolved.allowed_client_redirect_uris, Vec::<String>::new());
    }

    #[test]
    fn resolve_auth_preserves_explicit_all_https_redirect_opt_in() {
        let cfg = AuthFileConfig {
            mode: Some("oauth".to_string()),
            public_url: Some("https://lab.example.com".to_string()),
            google_client_id: Some("client-id".to_string()),
            google_client_secret: Some("client-secret".to_string()),
            admin_email: Some("admin@example.com".to_string()),
            allowed_client_redirect_uris: Some(vec!["https://*".to_string()]),
            ..AuthFileConfig::default()
        };

        let resolved = resolve_oauth_fixture(&cfg);

        assert_eq!(
            resolved.allowed_client_redirect_uris,
            vec!["https://*".to_string()]
        );
    }

    #[test]
    fn oauth_machine_config_deserializes() {
        let cfg = toml::from_str::<LabConfig>(
            r#"
[oauth.machines.node-a]
target_url = "http://100.64.0.10:38935/callback/node-a"
description = "Node A Claude callback target"
default_port = 38935
"#,
        )
        .expect("oauth machine config should parse");

        assert_eq!(
            cfg.oauth.machines["node-a"].target_url,
            "http://100.64.0.10:38935/callback/node-a"
        );
        assert_eq!(
            cfg.oauth.machines["node-a"].description.as_deref(),
            Some("Node A Claude callback target")
        );
        assert_eq!(cfg.oauth.machines["node-a"].default_port, Some(38935));
    }

    #[test]
    fn oauth_machine_defaults_keep_partial_configs_valid() {
        let cfg = toml::from_str::<LabConfig>(
            r#"
[web]
assets_dir = "/tmp/labby"
"#,
        )
        .expect("config without oauth section should still parse");

        assert!(cfg.oauth.machines.is_empty());
        assert_eq!(cfg.web.assets_dir, Some(PathBuf::from("/tmp/labby")));
    }

    #[test]
    fn file_stash_defaults_are_bounded_and_invalid_limits_fail_startup_validation() {
        let mut config = LabConfig::default();
        assert_eq!(config.file_stash.max_file_bytes, 104_857_600);
        assert_eq!(config.file_stash.principal_quota_bytes, 1_073_741_824);
        assert_eq!(config.file_stash.instance_quota_bytes, 10_737_418_240);
        assert_eq!(config.file_stash.max_live_files_per_instance, 100_000);
        assert_eq!(config.file_stash.queue_capacity, 64);
        assert_eq!(config.file_stash.max_concurrent_uploads_per_principal, 2);
        assert_eq!(config.file_stash.max_concurrent_uploads_per_instance, 8);
        assert_eq!(config.file_stash.max_concurrent_downloads, 16);
        assert_eq!(config.file_stash.download_idle_seconds, 30);
        assert_eq!(config.file_stash.download_total_seconds, 600);
        assert!(config.validate().is_ok());
        config.file_stash.queue_capacity = 0;
        assert!(config.validate().is_err());
        let mut config = LabConfig::default();
        config.file_stash.pending_ttl_seconds = config.file_stash.upload_total_seconds;
        assert!(config.validate().is_err());
    }

    #[test]
    fn file_stash_rejects_every_resource_limit_outside_its_boundary() {
        macro_rules! invalid {
            ($field:ident, $value:expr) => {{
                let mut config = LabConfig::default();
                config.file_stash.$field = $value;
                assert!(
                    config.validate().is_err(),
                    "{} accepted an invalid boundary value",
                    stringify!($field)
                );
            }};
        }
        invalid!(max_file_bytes, 0);
        invalid!(principal_quota_bytes, 0);
        invalid!(instance_quota_bytes, 0);
        invalid!(max_live_files_per_principal, 0);
        invalid!(max_live_files_per_instance, 1);
        invalid!(page_size, 0);
        invalid!(max_query_bytes, 0);
        invalid!(max_header_bytes, 0);
        invalid!(grant_recipients_page_size, 0);
        invalid!(max_mcp_read_bytes, 0);
        invalid!(queue_capacity, 0);
        invalid!(database_deadline_ms, 0);
        invalid!(max_concurrent_uploads_per_principal, 0);
        invalid!(max_concurrent_uploads_per_instance, 0);
        invalid!(max_concurrent_downloads, 0);
        invalid!(max_concurrent_mcp_reads, 0);
        invalid!(upload_idle_seconds, 0);
        invalid!(upload_total_seconds, 0);
        invalid!(download_idle_seconds, 0);
        invalid!(download_total_seconds, 0);
        invalid!(pending_ttl_seconds, 0);
        invalid!(janitor_batch_size, 0);
        invalid!(janitor_backoff_max_seconds, 0);
        invalid!(janitor_interval_seconds, 0);

        invalid!(max_file_bytes, 1_073_741_825);
        invalid!(principal_quota_bytes, 107_374_182_401);
        invalid!(instance_quota_bytes, 1_099_511_627_777);
        invalid!(max_live_files_per_principal, 100_001);
        invalid!(max_live_files_per_instance, 1_000_001);
        invalid!(page_size, 201);
        invalid!(max_query_bytes, 1_025);
        invalid!(max_header_bytes, 65_537);
        invalid!(grant_recipients_page_size, 201);
        invalid!(max_mcp_read_bytes, 26_214_401);
        invalid!(queue_capacity, 1_025);
        invalid!(database_deadline_ms, 30_001);
        invalid!(max_concurrent_uploads_per_principal, 3);
        invalid!(max_concurrent_uploads_per_instance, 9);
        invalid!(max_concurrent_downloads, 257);
        invalid!(max_concurrent_mcp_reads, 5);
        invalid!(upload_idle_seconds, 31);
        invalid!(upload_total_seconds, 601);
        invalid!(download_idle_seconds, 31);
        invalid!(download_total_seconds, 601);
        invalid!(pending_ttl_seconds, 1_801);
        invalid!(janitor_batch_size, 101);
        invalid!(janitor_backoff_max_seconds, 301);
        invalid!(janitor_interval_seconds, 3_601);

        let mut config = LabConfig::default();
        config.file_stash.janitor_backoff_max_seconds = 1;
        assert!(config.validate().is_err());
    }

    #[test]
    fn leftover_workspace_table_does_not_block_startup() {
        let raw = "[workspace]\nroot = \"~/.labby/stash\"\n\n[mcp]\nport = 9876\n";
        validate_top_level_extension_boundary(raw).unwrap();
        let config: LabConfig = toml::from_str(raw).unwrap();
        config.validate().unwrap();
        assert_eq!(config.mcp.port, Some(9876));
    }

    #[test]
    fn web_ui_auth_disabled_env_prefers_canonical_alias() {
        let setting = resolve_web_ui_auth_disabled_values(Some("true"), Some("false"))
            .expect("env values should parse")
            .expect("setting should resolve");

        assert!(setting.disabled);
        assert_eq!(setting.source, WEB_UI_AUTH_DISABLED_ENV);
        assert!(!setting.legacy_alias);
    }

    #[test]
    fn web_ui_auth_disabled_env_accepts_legacy_alias() {
        let setting = resolve_web_ui_auth_disabled_values(None, Some("1"))
            .expect("env values should parse")
            .expect("setting should resolve");

        assert!(setting.disabled);
        assert_eq!(setting.source, WEB_UI_AUTH_DISABLED_LEGACY_ENV);
        assert!(setting.legacy_alias);
    }

    #[test]
    fn web_ui_auth_disabled_env_rejects_invalid_values() {
        let error = resolve_web_ui_auth_disabled_values(Some("sometimes"), None)
            .expect_err("invalid bool should fail");

        assert!(
            error
                .to_string()
                .contains("invalid LABBY_WEB_UI_AUTH_DISABLED value")
        );
    }

    #[test]
    fn secret_debug_redacts() {
        let s = Secret::new("hunter2".into());
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert_eq!(format!("{s}"), "[REDACTED]");
        assert_eq!(s.expose(), "hunter2");
    }

    #[test]
    fn secret_serialize_emits_placeholder_not_plaintext() {
        let s = Secret::new("super-secret-api-key".into());
        let json = serde_json::to_string(&s).expect("serialize must not fail");
        assert_eq!(
            json, "\"***REDACTED***\"",
            "Secret must serialize to placeholder"
        );
        assert!(
            !json.contains("super-secret-api-key"),
            "Secret must never emit plaintext through serde"
        );
    }

    #[test]
    fn suffix_collision_longest_wins() {
        let env = [("S_NODE_API_KEY_URL", "http://example.com")];
        let result = scan_instances_from("S", vars(&env));
        let inst = result
            .get("node_api_key")
            .expect("should find instance node_api_key");
        assert_eq!(
            inst.get("URL").expect("should have URL").expose(),
            "http://example.com"
        );
    }

    #[test]
    fn default_instance_parsed() {
        let env = [
            ("SVC_URL", "http://localhost"),
            ("SVC_API_KEY", "secret123"),
        ];
        let result = scan_instances_from("SVC", vars(&env));
        let def = result.get("default").expect("should find default");
        assert_eq!(def.get("URL").expect("URL").expose(), "http://localhost");
        assert_eq!(def.get("API_KEY").expect("API_KEY").expose(), "secret123");
        assert!(format!("{:?}", def.get("API_KEY").unwrap()).contains("[REDACTED]"));
    }

    #[test]
    fn named_instance_parsed() {
        let env = [
            ("UNRAID_NODE2_URL", "http://node2"),
            ("UNRAID_NODE2_TOKEN", "tok"),
        ];
        let result = scan_instances_from("UNRAID", vars(&env));
        let inst = result.get("node2").expect("should find node2");
        assert_eq!(inst.get("URL").expect("URL").expose(), "http://node2");
        assert_eq!(inst.get("TOKEN").expect("TOKEN").expose(), "tok");
        assert!(format!("{:?}", inst.get("TOKEN").unwrap()).contains("[REDACTED]"));
    }

    #[test]
    fn unrelated_vars_ignored() {
        let env = [
            ("SVC_URL", "http://localhost"),
            ("OTHER_URL", "http://other"),
        ];
        let result = scan_instances_from("SVC", vars(&env));
        assert_eq!(result.len(), 1);
        assert!(result.contains_key("default"));
    }

    #[test]
    fn username_is_plain_not_secret() {
        let env = [("SVC_USERNAME", "admin")];
        let result = scan_instances_from("SVC", vars(&env));
        let def = result.get("default").expect("should find default");
        assert!(!format!("{:?}", def.get("USERNAME").unwrap()).contains("[REDACTED]"));
    }

    // ─── write_service_creds tests ──────────────────────────────────────────

    fn example_cred() -> EnvCredential {
        EnvCredential {
            service: "example".to_owned(),
            url: Some("http://localhost:7878".to_owned()),
            secret: Some("abc123".to_owned()),
            env_field: "EXAMPLE_API_KEY".to_owned(),
        }
    }

    #[test]
    fn write_service_creds_adds_new_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        let outcome = write_service_creds(&path, &[example_cred()], false).unwrap();
        assert_eq!(outcome.skipped, Vec::<String>::new());
        assert_eq!(outcome.written, 2);
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("EXAMPLE_URL=http://localhost:7878"));
        assert!(content.contains("EXAMPLE_API_KEY=abc123"));
    }

    #[test]
    fn write_service_creds_preserves_comments_and_blanks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, "# my comment\nOTHER=val\n").unwrap();
        write_service_creds(&path, &[example_cred()], false).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("# my comment"));
        assert!(content.contains("OTHER=val"));
    }

    #[test]
    fn write_service_creds_conflict_skip_without_force() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, "EXAMPLE_API_KEY=oldvalue\n").unwrap();
        let outcome = write_service_creds(&path, &[example_cred()], false).unwrap();
        assert_ne!(outcome.skipped, Vec::<String>::new());
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("oldvalue"));
        assert!(!content.contains("abc123"));
    }

    #[test]
    fn write_service_creds_conflict_overwrite_with_force() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, "EXAMPLE_API_KEY=oldvalue\n").unwrap();
        let outcome = write_service_creds(&path, &[example_cred()], true).unwrap();
        assert_eq!(outcome.skipped, Vec::<String>::new());
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("abc123"));
        assert!(!content.contains("oldvalue"));
    }

    #[test]
    fn write_service_creds_is_idempotent_when_matching() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        write_service_creds(&path, &[example_cred()], false).unwrap();
        // Re-running with the exact same creds must be a written=0 no-op --
        // this is the signal crate::dispatch::gateway::config_store relies on
        // to skip a service-client refresh cycle.
        let outcome = write_service_creds(&path, &[example_cred()], false).unwrap();
        assert_eq!(outcome.written, 0);
        assert!(outcome.backup_path.is_none());
    }

    #[test]
    fn write_service_creds_quotes_value_with_special_chars() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        let cred = EnvCredential {
            service: "svc".to_owned(),
            url: None,
            secret: Some("has space".to_owned()),
            env_field: "SVC_KEY".to_owned(),
        };
        write_service_creds(&path, &[cred], false).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("SVC_KEY=\"has space\""));
    }

    #[test]
    fn upstream_oauth_pkce_parses() {
        let cfg = toml::from_str::<LabConfig>(
            r#"
[[upstream]]
name = "acme"
url = "https://acme.example.com/mcp"

[upstream.oauth]
mode = "authorization_code_pkce"
scopes = ["mcp"]

[upstream.oauth.registration]
strategy = "client_metadata_document"
url = "https://acme.example.com/.well-known/oauth-client"
"#,
        )
        .expect("pkce config should parse");

        let upstream = &cfg.upstream[0];
        let oauth = upstream.oauth.as_ref().expect("oauth present");
        assert!(matches!(
            oauth.mode,
            UpstreamOauthMode::AuthorizationCodePkce
        ));
        assert_eq!(oauth.scopes.as_deref(), Some(&["mcp".to_string()][..]));
        match &oauth.registration {
            UpstreamOauthRegistration::ClientMetadataDocument { url } => {
                assert_eq!(url, "https://acme.example.com/.well-known/oauth-client");
            }
            _ => panic!("expected client metadata document registration"),
        }
        upstream.validate().expect("validate ok");
    }

    #[test]
    fn upstream_oauth_preregistered_parses() {
        let cfg = toml::from_str::<LabConfig>(
            r#"
[[upstream]]
name = "acme"
url = "https://acme.example.com/mcp"

[upstream.oauth]
mode = "authorization_code_pkce"

[upstream.oauth.registration]
strategy = "preregistered"
client_id = "my-client"
"#,
        )
        .expect("preregistered config should parse");

        let upstream = &cfg.upstream[0];
        let oauth = upstream.oauth.as_ref().unwrap();
        match &oauth.registration {
            UpstreamOauthRegistration::Preregistered {
                client_id,
                client_secret_env,
            } => {
                assert_eq!(client_id, "my-client");
                assert!(client_secret_env.is_none());
            }
            _ => panic!("expected preregistered OAuth client"),
        }
    }

    #[test]
    fn upstream_oauth_google_provider_credential_source_parses() {
        let cfg = toml::from_str::<LabConfig>(
            r#"
[[upstream]]
name = "google-calendar"
url = "https://calendarmcp.googleapis.com/mcp/v1"

[upstream.oauth]
mode = "authorization_code_pkce"
scopes = ["https://www.googleapis.com/auth/calendar.events.readonly"]

[upstream.oauth.credential]
source = "google_provider"
account = "admin@example.com"

[upstream.oauth.registration]
strategy = "preregistered"
client_id = "google-client"
client_secret_env = "LABBY_GOOGLE_CLIENT_SECRET"
"#,
        )
        .expect("google provider credential config should parse");

        let oauth = cfg.upstream[0].oauth.as_ref().unwrap();
        assert_eq!(
            oauth.credential,
            UpstreamOauthCredentialSource::GoogleProvider {
                account: Some("admin@example.com".to_string()),
            }
        );
        cfg.upstream[0]
            .validate()
            .expect("shared Google configuration should validate");
    }

    #[test]
    fn upstream_oauth_credential_source_defaults_to_dedicated() {
        let cfg = toml::from_str::<LabConfig>(
            r#"
[[upstream]]
name = "acme"
url = "https://acme.example.com/mcp"

[upstream.oauth]
mode = "authorization_code_pkce"

[upstream.oauth.registration]
strategy = "preregistered"
client_id = "my-client"
"#,
        )
        .unwrap();
        assert_eq!(
            cfg.upstream[0].oauth.as_ref().unwrap().credential,
            UpstreamOauthCredentialSource::Dedicated
        );
    }

    #[test]
    fn upstream_oauth_preregistered_with_secret_parses() {
        let cfg = toml::from_str::<LabConfig>(
            r#"
[[upstream]]
name = "acme"
url = "https://acme.example.com/mcp"

[upstream.oauth]
mode = "authorization_code_pkce"

[upstream.oauth.registration]
strategy = "preregistered"
client_id = "my-client"
client_secret_env = "ACME_CLIENT_SECRET"
"#,
        )
        .expect("preregistered+secret config should parse");

        let upstream = &cfg.upstream[0];
        let oauth = upstream.oauth.as_ref().unwrap();
        match &oauth.registration {
            UpstreamOauthRegistration::Preregistered {
                client_id,
                client_secret_env,
            } => {
                assert_eq!(client_id, "my-client");
                assert_eq!(client_secret_env.as_deref(), Some("ACME_CLIENT_SECRET"));
            }
            _ => panic!("expected preregistered OAuth client with secret reference"),
        }
    }

    #[test]
    fn upstream_oauth_dynamic_parses() {
        let cfg = toml::from_str::<LabConfig>(
            r#"
[[upstream]]
name = "acme"
url = "https://acme.example.com/mcp"

[upstream.oauth]
mode = "authorization_code_pkce"

[upstream.oauth.registration]
strategy = "dynamic"
"#,
        )
        .expect("dynamic config should parse");

        let upstream = &cfg.upstream[0];
        let oauth = upstream.oauth.as_ref().unwrap();
        assert!(matches!(
            oauth.registration,
            UpstreamOauthRegistration::Dynamic
        ));
    }

    #[test]
    fn upstream_oauth_conflicts_with_bearer_token_env() {
        let cfg = toml::from_str::<LabConfig>(
            r#"
[[upstream]]
name = "acme"
url = "https://acme.example.com/mcp"
bearer_token_env = "ACME_TOKEN"

[upstream.oauth]
mode = "authorization_code_pkce"

[upstream.oauth.registration]
strategy = "dynamic"
"#,
        )
        .expect("config parses; validation is a separate step");

        let err = cfg.upstream[0].validate().unwrap_err();
        match err {
            ConfigError::ConflictingAuth { name } => assert_eq!(name, "acme"),
            _ => panic!("expected ConflictingAuth"),
        }
    }

    #[test]
    fn code_mode_is_root_level_config() {
        let cfg = toml::from_str::<LabConfig>(
            r#"
[code_mode]
enabled = true
timeout_ms = 2500

[[upstream]]
name = "acme"
url = "https://acme.example.com/mcp"
"#,
        )
        .expect("root code_mode parses");

        assert!(cfg.code_mode.enabled);
        assert_eq!(cfg.code_mode.timeout_ms, 2500);
        cfg.validate().expect("root code_mode validates");
    }

    #[test]
    fn code_mode_is_root_level_config_with_default_limits() {
        let default_cfg = LabConfig::default();
        assert_eq!(default_cfg.code_mode.timeout_ms, 300_000);
        assert_eq!(default_cfg.code_mode.max_source_bytes, 1024 * 1024);
        assert_eq!(default_cfg.code_mode.max_response_bytes, 24 * 1024);
        assert_eq!(default_cfg.code_mode.max_response_tokens, 6000);

        let cfg = toml::from_str::<LabConfig>(
            r"
[code_mode]
timeout_ms = 2500
max_source_bytes = 65536
max_response_bytes = 12000
max_response_tokens = 3000
",
        )
        .expect("root code_mode parses");

        assert_eq!(cfg.code_mode.timeout_ms, 2500);
        assert_eq!(cfg.code_mode.max_source_bytes, 65_536);
        assert_eq!(cfg.code_mode.max_response_bytes, 12000);
        assert_eq!(cfg.code_mode.max_response_tokens, 3000);
    }

    #[test]
    fn upstream_request_timeout_is_root_level_config() {
        let default_cfg = LabConfig::default();
        assert_eq!(
            default_cfg.upstream_request_timeout(),
            Duration::from_secs(30)
        );

        let cfg = toml::from_str::<LabConfig>(
            r"
upstream_request_timeout_ms = 60000
",
        )
        .expect("root upstream request timeout parses");

        assert_eq!(cfg.upstream_request_timeout_ms, Some(60_000));
        assert_eq!(cfg.upstream_request_timeout(), Duration::from_mins(1));
        cfg.validate().expect("timeout validates");
    }

    /// The HTTP transport backstop must never fire before the upstream deadline
    /// it wraps. A fixed 30s cap in the router used to override both settings:
    /// a 60s `upstream_request_timeout_ms` still returned a bare 504 at 30s,
    /// discarding a tool call that went on to succeed.
    #[test]
    fn http_request_timeout_never_undercuts_configured_upstream_deadlines() {
        for toml_src in [
            "",
            "upstream_request_timeout_ms = 60000",
            // Both knobs at the top of their validated ranges.
            "upstream_request_timeout_ms = 300000\nupstream_relay_timeout_ms = 1800000",
            // Relay left at its 5 minute default while the pooled path is raised.
            "upstream_request_timeout_ms = 120000",
            // Relay raised while the pooled path stays at its default.
            "upstream_relay_timeout_ms = 900000",
        ] {
            let cfg = toml::from_str::<LabConfig>(toml_src).expect("config parses");
            cfg.validate().expect("config validates");

            let http = cfg.http_request_timeout();
            assert!(
                http > cfg.upstream_request_timeout(),
                "http timeout {http:?} must exceed the pooled upstream deadline {:?} for {toml_src:?}",
                cfg.upstream_request_timeout(),
            );
            assert!(
                http > cfg.upstream_relay_timeout(),
                "http timeout {http:?} must exceed the relay deadline {:?} for {toml_src:?}",
                cfg.upstream_relay_timeout(),
            );
        }
    }

    /// A Code Mode run is carried by the HTTP request that started it, so the
    /// transport backstop must also cover `code_mode.timeout_ms`; otherwise a
    /// long run outlives its own response.
    #[test]
    fn http_request_timeout_never_undercuts_code_mode_timeout() {
        let cfg = toml::from_str::<LabConfig>(
            "upstream_request_timeout_ms = 60000\nupstream_relay_timeout_ms = 60000\n[code_mode]\ntimeout_ms = 180000\n",
        )
        .expect("config parses");
        cfg.validate().expect("config validates");
        let http = cfg.http_request_timeout();
        assert!(
            http > Duration::from_millis(cfg.code_mode.timeout_ms),
            "http timeout {http:?} must exceed the Code Mode deadline {} ms",
            cfg.code_mode.timeout_ms
        );
    }

    /// The 5 minute relay default is the binding constraint out of the box, so
    /// a default deployment must not cap HTTP requests at the 30s pooled value.
    #[test]
    fn http_request_timeout_default_accommodates_the_relay_path() {
        let cfg = LabConfig::default();
        assert_eq!(
            cfg.http_request_timeout(),
            cfg.upstream_relay_timeout() + HTTP_REQUEST_TIMEOUT_MARGIN,
        );
        assert!(cfg.http_request_timeout() > Duration::from_secs(30));
    }

    #[test]
    fn upstream_relay_timeout_defaults_to_five_minutes_and_is_configurable() {
        // Unset → 5 minute default (NOT the 30s request-timeout default), so a
        // relayed elicitation is not aborted while a human is answering.
        let default_cfg = LabConfig::default();
        assert_eq!(default_cfg.upstream_relay_timeout_ms, None);
        assert_eq!(default_cfg.upstream_relay_timeout(), Duration::from_mins(5));

        let cfg = toml::from_str::<LabConfig>(
            r"
upstream_relay_timeout_ms = 600000
",
        )
        .expect("root upstream relay timeout parses");
        assert_eq!(cfg.upstream_relay_timeout_ms, Some(600_000));
        assert_eq!(cfg.upstream_relay_timeout(), Duration::from_mins(10));
        cfg.validate().expect("relay timeout validates");
    }

    #[test]
    fn upstream_relay_timeout_rejects_out_of_range() {
        // Above the 30 min ceiling.
        let too_big = LabConfig {
            upstream_relay_timeout_ms: Some(1_800_001),
            ..LabConfig::default()
        };
        assert!(matches!(
            too_big.validate(),
            Err(ConfigError::InvalidUpstreamRelayTimeout { value: 1_800_001 })
        ));

        // Zero is rejected just like the request timeout.
        let zero = LabConfig {
            upstream_relay_timeout_ms: Some(0),
            ..LabConfig::default()
        };
        assert!(matches!(
            zero.validate(),
            Err(ConfigError::InvalidUpstreamRelayTimeout { value: 0 })
        ));
    }

    #[test]
    fn catalog_notification_timeout_defaults_to_five_seconds_and_is_configurable() {
        let default_cfg = LabConfig::default();
        assert_eq!(default_cfg.mcp.catalog_notification_timeout_ms, None);

        let cfg = toml::from_str::<LabConfig>(
            r"
[mcp]
catalog_notification_timeout_ms = 2500
",
        )
        .expect("mcp catalog notification timeout parses");

        assert_eq!(cfg.mcp.catalog_notification_timeout_ms, Some(2_500));
        cfg.validate()
            .expect("catalog notification timeout validates");
    }

    #[test]
    fn catalog_notification_timeout_rejects_out_of_range() {
        let too_big = LabConfig {
            mcp: McpPreferences {
                catalog_notification_timeout_ms: Some(60_001),
                ..McpPreferences::default()
            },
            ..LabConfig::default()
        };
        assert!(matches!(
            too_big.validate(),
            Err(ConfigError::InvalidCatalogNotificationTimeout { value: 60_001 })
        ));

        let zero = LabConfig {
            mcp: McpPreferences {
                catalog_notification_timeout_ms: Some(0),
                ..McpPreferences::default()
            },
            ..LabConfig::default()
        };
        assert!(matches!(
            zero.validate(),
            Err(ConfigError::InvalidCatalogNotificationTimeout { value: 0 })
        ));
    }

    #[test]
    fn code_mode_validation_rejects_unbounded_execution_settings() {
        let cfg = toml::from_str::<LabConfig>(
            r"
[code_mode]
timeout_ms = 0
",
        )
        .expect("code_mode parses");
        assert!(matches!(
            cfg.validate(),
            Err(ConfigError::InvalidCodeModeTimeout { value: 0 })
        ));

        let cfg = toml::from_str::<LabConfig>(
            r"
[code_mode]
timeout_ms = 5000
max_response_bytes = 100
",
        )
        .expect("code_mode parses");
        assert!(matches!(
            cfg.validate(),
            Err(ConfigError::InvalidCodeModeMaxResponseBytes { value: 100 })
        ));

        let cfg = toml::from_str::<LabConfig>(
            r"
[code_mode]
timeout_ms = 5000
max_response_tokens = 100
",
        )
        .expect("code_mode parses");
        assert!(matches!(
            cfg.validate(),
            Err(ConfigError::InvalidCodeModeMaxResponseTokens { value: 100 })
        ));
    }

    #[test]
    fn protected_route_legacy_backend_path_folds_into_backend_url() {
        let mut cfg = toml::from_str::<LabConfig>(
            r#"
[[protected_mcp_routes]]
name = "tools"
enabled = true
public_host = "mcp.example.com"
public_path = "/tools"
backend_url = "http://10.0.0.12:3100"
backend_mcp_path = "/mcp"
"#,
        )
        .expect("protected route parses");

        cfg.normalize_protected_mcp_routes()
            .expect("protected route normalizes");

        assert_eq!(
            cfg.protected_mcp_routes[0].backend_url,
            "http://10.0.0.12:3100/mcp"
        );
        assert_eq!(cfg.protected_mcp_routes[0].backend_mcp_path, "/mcp");
    }

    #[test]
    fn protected_route_public_host_keeps_port_and_folds_default_port() {
        let mut cfg = toml::from_str::<LabConfig>(
            r#"
[[protected_mcp_routes]]
name = "vml"
public_host = "Mac.Example.ts.net:5300"
public_path = "/vml"
backend_url = "http://10.0.0.12:3100/mcp"

[[protected_mcp_routes]]
name = "tools"
public_host = "mcp.example.com:443"
public_path = "/tools"
backend_url = "http://10.0.0.12:3100/mcp"
"#,
        )
        .expect("protected routes parse");

        cfg.normalize_protected_mcp_routes()
            .expect("protected routes normalize");

        assert_eq!(
            cfg.protected_mcp_routes[0].public_resource(),
            "https://mac.example.ts.net:5300/vml"
        );
        assert_eq!(
            cfg.protected_mcp_routes[1].public_resource(),
            "https://mcp.example.com/tools"
        );
    }

    #[test]
    fn protected_route_named_upstream_allows_empty_backend_url() {
        let mut cfg = toml::from_str::<LabConfig>(
            r#"
[[protected_mcp_routes]]
name = "telemetry"
enabled = true
public_host = "mcp.example.com"
public_path = "/telemetry"
upstream = " telemetry "
"#,
        )
        .expect("protected route parses");

        cfg.normalize_protected_mcp_routes()
            .expect("upstream route normalizes");

        assert_eq!(
            cfg.protected_mcp_routes[0].upstream.as_deref(),
            Some("telemetry")
        );
        assert_eq!(cfg.protected_mcp_routes[0].backend_url, "");
        assert_eq!(cfg.protected_mcp_routes[0].backend_mcp_path, "/mcp");
    }

    #[test]
    fn protected_route_gateway_subset_target_parses() {
        let toml = r#"
[[protected_mcp_routes]]
name = "ops"
public_host = "mcp.example.com"
public_path = "/ops"
scopes = ["mcp:ops"]

[protected_mcp_routes.target]
kind = "gateway_subset"
upstreams = ["gateway-alpha", "gateway-beta", " gateway-gamma "]
services = ["gateway"]
expose_code_mode = true
"#;

        let cfg = parse_normalized_config(toml);
        let route = &cfg.protected_mcp_routes[0];

        assert_eq!(route.name, "ops");
        assert_eq!(route.backend_url, "");
        assert_eq!(route.upstream, None);
        assert!(route.is_gateway_subset());
        let target = route.gateway_subset_target().expect("gateway subset");
        assert_eq!(
            target.upstreams,
            vec!["gateway-alpha", "gateway-beta", "gateway-gamma"]
        );
        assert_eq!(target.services, vec!["gateway"]);
        assert!(target.expose_code_mode);
    }

    #[test]
    fn protected_route_legacy_backend_url_maps_to_proxy_target() {
        let toml = r#"
[[protected_mcp_routes]]
name = "telemetry"
public_host = "mcp.example.com"
public_path = "/telemetry"
backend_url = "http://10.0.0.2:3100/mcp"
"#;

        let cfg = parse_normalized_config(toml);
        let route = &cfg.protected_mcp_routes[0];

        assert!(matches!(
            route.effective_target(),
            ProtectedMcpRouteEffectiveTarget::BackendUrl { .. }
        ));
    }

    #[test]
    fn protected_route_rejects_target_with_legacy_backend() {
        let toml = r#"
[[protected_mcp_routes]]
name = "bad"
public_host = "mcp.example.com"
public_path = "/bad"
backend_url = "http://10.0.0.2:3100/mcp"

[protected_mcp_routes.target]
kind = "gateway_subset"
upstreams = ["gateway-beta"]
"#;

        let mut cfg: LabConfig = toml::from_str(toml).expect("parse");
        let err = cfg
            .normalize_protected_mcp_routes()
            .expect_err("target and backend_url must conflict");
        assert!(err.to_string().contains(
            "protected MCP route target cannot be combined with upstream or backend_url"
        ));
    }

    #[test]
    fn protected_route_rejects_empty_gateway_subset_entries() {
        let toml = r#"
[[protected_mcp_routes]]
name = "bad"
public_host = "mcp.example.com"
public_path = "/bad"

[protected_mcp_routes.target]
kind = "gateway_subset"
upstreams = ["gateway-alpha", " "]
"#;

        let mut cfg: LabConfig = toml::from_str(toml).expect("parse");
        let err = cfg
            .normalize_protected_mcp_routes()
            .expect_err("empty upstream entry must fail");
        assert!(err.to_string().contains("target.upstreams"));
        assert!(
            err.to_string()
                .contains("gateway_subset target entries must not be empty")
        );
    }

    #[test]
    fn protected_route_allows_same_gateway_subset_path_on_different_hosts() {
        let toml = r#"
[[upstream]]
name = "gateway-alpha"
enabled = false
url = "https://gateway-alpha.example.com/mcp"

[[protected_mcp_routes]]
name = "media-a"
public_host = "mcp-a.example.com"
public_path = "/ops"

[protected_mcp_routes.target]
kind = "gateway_subset"
upstreams = ["gateway-alpha"]

[[protected_mcp_routes]]
name = "media-b"
public_host = "mcp-b.example.com"
public_path = "/ops"

[protected_mcp_routes.target]
kind = "gateway_subset"
upstreams = ["gateway-alpha"]
"#;

        let mut cfg: LabConfig = toml::from_str(toml).expect("parse");
        cfg.normalize_protected_mcp_routes()
            .expect("host and path together identify a protected route");
        cfg.validate()
            .expect("same subset path on distinct hosts is valid");
    }

    #[test]
    fn config_validation_rejects_reserved_protected_route_path() {
        let toml = r#"
[[protected_mcp_routes]]
name = "bad"
public_host = "mcp.example.com"
public_path = "/v1"
backend_url = "http://10.0.0.2:3100/mcp"
"#;

        let mut cfg: LabConfig = toml::from_str(toml).expect("parse");
        cfg.normalize_protected_mcp_routes()
            .expect("normalization should not hide validation failure");
        let err = cfg
            .validate()
            .expect_err("reserved protected route path must fail validation");

        assert!(err.to_string().contains("public_path"));
        assert!(err.to_string().contains("reserved"));
    }

    #[test]
    fn config_validation_rejects_public_callback_relay_protected_route_path() {
        let toml = r#"
[[protected_mcp_routes]]
name = "bad"
public_host = "mcp.example.com"
public_path = "/callback/devhost"
backend_url = "http://10.0.0.2:3100/mcp"
"#;

        let mut cfg: LabConfig = toml::from_str(toml).expect("parse");
        cfg.normalize_protected_mcp_routes()
            .expect("normalization should not hide validation failure");
        let err = cfg
            .validate()
            .expect_err("callback relay protected route path must fail validation");

        assert!(err.to_string().contains("public_path"));
        assert!(err.to_string().contains("reserved"));
    }

    #[test]
    fn config_validation_rejects_empty_gateway_subset_target() {
        let toml = r#"
[[protected_mcp_routes]]
name = "empty"
public_host = "mcp.example.com"
public_path = "/empty"

[protected_mcp_routes.target]
kind = "gateway_subset"
"#;

        let mut cfg: LabConfig = toml::from_str(toml).expect("parse");
        cfg.normalize_protected_mcp_routes()
            .expect("normalization should not hide validation failure");
        let err = cfg
            .validate()
            .expect_err("empty gateway_subset target must fail validation");

        assert!(err.to_string().contains("gateway_subset target"));
    }

    #[test]
    fn config_validation_accepts_gateway_subset_loadout_target() {
        let toml = r#"
[[upstream]]
name = "gateway-alpha"
enabled = false
url = "https://gateway-alpha.example.com/mcp"

[[loadouts]]
name = "sd"
upstreams = ["gateway-alpha"]

[[protected_mcp_routes]]
name = "sd"
public_host = "sd.example.com"
public_path = "/mcp"
scopes = ["mcp:read"]

[protected_mcp_routes.target]
kind = "gateway_subset"
loadout = " sd "
"#;
        let mut cfg: LabConfig = toml::from_str(toml).expect("parse");

        cfg.normalize_protected_mcp_routes()
            .expect("loadout route normalization succeeds");
        cfg.validate().expect("known loadout route is valid");
        let ProtectedMcpRouteTarget::GatewaySubset(target) = cfg.protected_mcp_routes[0]
            .target
            .as_ref()
            .expect("gateway subset target");
        assert_eq!(target.loadout.as_deref(), Some("sd"));
    }

    #[test]
    fn config_validation_rejects_unknown_gateway_subset_targets() {
        let toml = r#"
[[upstream]]
name = "gateway-alpha"
url = "https://gateway_alpha.example.com/mcp"

[[protected_mcp_routes]]
name = "ops"
public_host = "mcp.example.com"
public_path = "/ops"

[protected_mcp_routes.target]
kind = "gateway_subset"
upstreams = ["sonnar"]
services = ["gateway", "nope"]
"#;

        let mut cfg: LabConfig = toml::from_str(toml).expect("parse");
        cfg.normalize_protected_mcp_routes()
            .expect("normalization should not hide validation failure");
        let err = cfg
            .validate()
            .expect_err("unknown gateway_subset targets must fail validation");

        assert!(
            err.to_string().contains("sonnar") || err.to_string().contains("nope"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn config_validation_allows_stale_targets_on_disabled_gateway_subset_routes() {
        let toml = r#"
[[protected_mcp_routes]]
name = "retired-ops"
enabled = false
public_host = "mcp.example.com"
public_path = "/ops"

[protected_mcp_routes.target]
kind = "gateway_subset"
upstreams = ["removed-upstream"]
services = ["removed-service"]
"#;

        let mut cfg: LabConfig = toml::from_str(toml).expect("parse");
        cfg.normalize_protected_mcp_routes()
            .expect("disabled route remains structurally valid");
        cfg.validate()
            .expect("disabled routes must not block gateway startup");
    }

    // ── Code Mode: CodeModeConfig defaults ───────────────────────────────────

    #[test]
    fn code_mode_config_token_estimate_divisor_defaults_to_4() {
        let config = CodeModeConfig::default();
        // PRESENCE: default divisor is exactly 4
        assert_eq!(
            config.token_estimate_divisor, 4,
            "token_estimate_divisor default must be 4"
        );
        // ABSENCE: it is not 0 or 1 (which would drastically change truncation)
        assert_ne!(config.token_estimate_divisor, 0);
        assert_ne!(config.token_estimate_divisor, 1);
    }

    #[test]
    fn code_mode_config_defaults_are_sane() {
        let config = CodeModeConfig::default();
        // PRESENCE: timeout and output limits are positive
        assert!(config.timeout_ms > 0);
        assert!(config.max_response_bytes > 0);
        assert!(config.max_response_tokens > 0);
        // ABSENCE: never past the validated ceiling
        assert!(config.timeout_ms <= labby_runtime::gateway_config::MAX_CODE_MODE_TIMEOUT_MS);
    }

    // ── Process-wide atomic flags ─────────────────────────────────────────────

    #[test]
    fn process_code_mode_flag_round_trips() {
        let _guard = process_code_mode_test_guard();

        set_process_code_mode_enabled_for_test(true);
        assert!(
            process_code_mode_enabled(),
            "code_mode must be true after set_process_code_mode_enabled(true)"
        );

        set_process_code_mode_enabled_for_test(false);
        assert!(
            !process_code_mode_enabled(),
            "code_mode must be false after set_process_code_mode_enabled(false)"
        );
    }

    // ── T3: secret file permission tests (S2) ────────────────────────────────

    #[cfg(unix)]
    fn file_mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .unwrap_or_else(|e| panic!("metadata {}: {e}", path.display()))
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    #[cfg(unix)]
    fn write_service_creds_creates_file_with_mode_0o600() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env_path = dir.path().join(".env");

        let creds = [EnvCredential {
            service: "myservice".to_string(),
            url: None,
            secret: Some("supersecret".to_string()),
            env_field: "MYSERVICE_TOKEN".to_string(),
        }];

        write_service_creds(&env_path, &creds, false).expect("write_service_creds");

        assert_eq!(
            file_mode(&env_path),
            0o600,
            ".env must be 0o600 after write_service_creds"
        );
    }

    // Backup-file 0o600 perms and retention pruning are covered directly by
    // env_merge's own unix_perms_set_to_0600 / backup_pruning_keeps_last_ten
    // tests -- write_service_creds delegates entirely to env_merge::merge for
    // that behavior and adds no file-handling logic of its own.

    #[test]
    #[cfg(unix)]
    fn heal_env_file_permissions_tightens_loose_env() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let env_path = dir.path().join(".env");
        std::fs::write(&env_path, "TOKEN=secret\n").expect("write");
        std::fs::set_permissions(&env_path, std::fs::Permissions::from_mode(0o644))
            .expect("chmod 644");

        heal_env_file_permissions(&env_path);

        assert_eq!(
            file_mode(&env_path),
            0o600,
            "heal must tighten .env to 0o600"
        );
    }

    #[test]
    #[cfg(unix)]
    fn heal_env_file_permissions_tightens_backup_files() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let env_path = dir.path().join(".env");
        let bak_path = dir.path().join(".env.bak.1234567890");

        std::fs::write(&env_path, "TOKEN=secret\n").expect("write env");
        std::fs::write(&bak_path, "TOKEN=oldsecret\n").expect("write bak");

        for p in [&env_path, &bak_path] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");
        }

        heal_env_file_permissions(&env_path);

        assert_eq!(file_mode(&env_path), 0o600, ".env must be healed");
        assert_eq!(file_mode(&bak_path), 0o600, ".env.bak.* must be healed");
    }

    // usage_telemetry_enabled() delegates to the pure resolve_usage_telemetry_enabled()
    // so these tests never need to mutate process env (this crate forbids
    // `unsafe`, and `std::env::set_var`/`remove_var` are `unsafe fn` as of
    // Rust 2024) — same shape as the resolve_web_ui_auth_disabled_values
    // tests above.
    #[test]
    fn usage_telemetry_enabled_defaults_true_when_unset() {
        assert!(
            resolve_usage_telemetry_enabled(None),
            "usage telemetry must default to enabled when the env var is unset"
        );
    }

    #[test]
    fn usage_telemetry_enabled_false_when_set_to_1() {
        assert!(
            !resolve_usage_telemetry_enabled(Some("1")),
            "usage telemetry must be disabled when the env var is \"1\""
        );
    }

    #[test]
    fn usage_telemetry_enabled_true_for_other_values() {
        assert!(
            resolve_usage_telemetry_enabled(Some("true")),
            "only the exact value \"1\" should disable usage telemetry"
        );
        assert!(
            resolve_usage_telemetry_enabled(Some("0")),
            "\"0\" is not the disable sentinel; telemetry stays enabled"
        );
    }

    #[test]
    fn usage_db_path_is_under_dot_labby_home_dir() {
        let path = usage_db_path().unwrap();
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("usage.db"));
        assert_eq!(
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
            Some(".labby")
        );
    }

    /// Review finding on lab-eyeuv: the reserved-prefix guard was added to
    /// `labby_runtime`'s copy of `normalize_protected_mcp_routes`, but
    /// `load_toml` runs THIS copy — and the route scopes mounted by
    /// `cli/serve.rs` are built from this config. The guard has to live on
    /// both, and this test pins the serve-path copy specifically.
    #[test]
    fn serve_path_normalization_rejects_reserved_in_process_upstreams() {
        let mut route: ProtectedMcpRouteConfig = toml::from_str(
            "name=\"scoped\"\npublic_host=\"mcp.example.com\"\npublic_path=\"/svc\"\n",
        )
        .unwrap();
        route.backend_url = String::new();
        route.target = Some(ProtectedMcpRouteTarget::GatewaySubset(
            ProtectedGatewaySubsetTarget {
                project_id: None,
                upstreams: vec![format!("{IN_PROCESS_UPSTREAM_PREFIX}setup")],
                services: Vec::new(),
                expose_code_mode: false,
                loadout: None,
            },
        ));
        let mut cfg = LabConfig {
            protected_mcp_routes: vec![route],
            ..LabConfig::default()
        };

        let error = cfg
            .normalize_protected_mcp_routes()
            .expect_err("the serve-path copy must reject the reserved prefix");
        let rendered = error.to_string();
        assert!(rendered.contains("__in_process__setup"), "{rendered}");
    }

    #[test]
    fn serve_path_project_id_normalization_is_bounded_and_compatible() {
        fn config(project_id: Option<String>) -> LabConfig {
            let mut route: ProtectedMcpRouteConfig = toml::from_str(
                "name=\"scoped\"\npublic_host=\"mcp.example.com\"\npublic_path=\"/svc\"\n",
            )
            .unwrap();
            route.backend_url = String::new();
            route.target = Some(ProtectedMcpRouteTarget::GatewaySubset(
                ProtectedGatewaySubsetTarget {
                    project_id,
                    ..Default::default()
                },
            ));
            LabConfig {
                protected_mcp_routes: vec![route],
                ..Default::default()
            }
        }

        let mut omitted = config(None);
        omitted
            .normalize_protected_mcp_routes()
            .expect("legacy None");
        let Some(ProtectedMcpRouteTarget::GatewaySubset(target)) =
            omitted.protected_mcp_routes[0].target.as_ref()
        else {
            unreachable!()
        };
        assert_eq!(target.project_id, None);

        let max = labby_runtime::gateway_config::MAX_PROJECT_ID_LEN;
        let expected = "x".repeat(max);
        let mut trimmed = config(Some(format!("  {expected}  ")));
        trimmed.normalize_protected_mcp_routes().expect("128 bytes");
        let Some(ProtectedMcpRouteTarget::GatewaySubset(target)) =
            trimmed.protected_mcp_routes[0].target.as_ref()
        else {
            unreachable!()
        };
        assert_eq!(target.project_id.as_deref(), Some(expected.as_str()));

        for invalid in ["   ".to_string(), "x".repeat(max + 1)] {
            assert!(
                config(Some(invalid))
                    .normalize_protected_mcp_routes()
                    .is_err()
            );
        }
    }
}

#[cfg(all(test, feature = "gateway"))]
mod gateway_bearer_reload_tests {
    #[test]
    fn dotenv_bearer_reload_preserves_external_env_authority() {
        #[cfg(target_os = "macos")]
        let dir = tempfile::tempdir_in("/private/tmp").unwrap();
        #[cfg(not(target_os = "macos"))]
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        std::fs::write(&path, "LABBY_DOTENV_RELOAD_MANAGED=original-file\nLABBY_DOTENV_RELOAD_EXTERNAL=ignored-file\nLABBY_PUBLIC_URL=https://old.example.ts.net:8443\n").unwrap();
        // A subprocess exercises the real startup loader without modifying the
        // environment of ordinary cargo-test threads or other test managers.
        let external_name = if cfg!(windows) {
            "Labby_Dotenv_Reload_External"
        } else {
            "LABBY_DOTENV_RELOAD_EXTERNAL"
        };
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "config::gateway_bearer_reload_tests::startup_dotenv_reload_child",
                "--ignored",
                "--nocapture",
            ])
            .env("LABBY_HOME", dir.path())
            .env(external_name, "external-authority")
            .env_remove("LABBY_DOTENV_RELOAD_MANAGED")
            .env_remove("LABBY_PUBLIC_URL")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "isolated startup regression failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "child fixture must actually execute"
        );
    }

    #[test]
    #[ignore = "subprocess fixture for dotenv_bearer_reload_preserves_external_env_authority"]
    fn startup_dotenv_reload_child() {
        super::load_dotenv().unwrap();
        assert!(super::env_key_set_outside_dotenv(
            "LABBY_DOTENV_RELOAD_EXTERNAL"
        ));
        assert!(!super::env_key_set_outside_dotenv(
            "LABBY_DOTENV_RELOAD_MANAGED"
        ));
        assert_eq!(
            labby_gateway::upstream::auth::configured_bearer_token("LABBY_DOTENV_RELOAD_MANAGED")
                .as_deref(),
            Some("original-file")
        );
        let path = super::dotenv_path().unwrap();
        std::fs::write(&path, "LABBY_DOTENV_RELOAD_MANAGED=replacement-file\nLABBY_DOTENV_RELOAD_EXTERNAL=replacement-file\nLABBY_PUBLIC_URL=https://new.example.ts.net\n").unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args([
            "--exact",
            "config::gateway_bearer_reload_tests::fresh_child_reloads_file_environment",
            "--ignored",
            "--nocapture",
        ]);
        super::remove_dotenv_from_child_environment(&mut command);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        assert_eq!(
            std::env::var("LABBY_DOTENV_RELOAD_MANAGED").unwrap(),
            "original-file"
        );
        assert_eq!(
            labby_gateway::upstream::auth::configured_bearer_token("LABBY_DOTENV_RELOAD_MANAGED")
                .as_deref(),
            Some("replacement-file"),
            "initial dotenv process snapshot must not mask changed installation credentials"
        );
        assert_eq!(
            labby_gateway::upstream::auth::configured_bearer_token("LABBY_DOTENV_RELOAD_EXTERNAL")
                .as_deref(),
            Some("external-authority")
        );
        std::fs::write(&path, "LABBY_DOTENV_RELOAD_EXTERNAL=replacement-file\n").unwrap();
        assert!(
            labby_gateway::upstream::auth::configured_bearer_token("LABBY_DOTENV_RELOAD_MANAGED")
                .is_none(),
            "deleting a file-managed key must not resurrect its startup snapshot"
        );
    }

    #[test]
    #[ignore = "subprocess fixture for startup_dotenv_reload_child"]
    fn fresh_child_reloads_file_environment() {
        assert!(std::env::var_os("LABBY_DOTENV_RELOAD_MANAGED").is_none());
        assert!(std::env::var_os("LABBY_PUBLIC_URL").is_none());
        super::load_dotenv().unwrap();
        assert_eq!(
            std::env::var("LABBY_PUBLIC_URL").unwrap(),
            "https://new.example.ts.net"
        );
        assert_eq!(
            std::env::var("LABBY_DOTENV_RELOAD_MANAGED").unwrap(),
            "replacement-file"
        );
        assert_eq!(
            std::env::var("LABBY_DOTENV_RELOAD_EXTERNAL").unwrap(),
            "external-authority"
        );
    }
}
