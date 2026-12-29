use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context as _, Result};

mod args;
mod code;
mod dispatch;
mod list;
mod oauth;
mod secret_env_input;

pub use args::*;

use dispatch::dispatch_command;

use crate::config::{LabConfig, config_toml_path, resolve_auth_for_config};
use crate::dispatch::clients::SharedServiceClients;
use crate::dispatch::gateway::config_store::LabConfigStore;
use crate::dispatch::gateway::install_gateway_manager;
use crate::dispatch::gateway::manager::{
    GatewayManager, GatewayManagerConfig, GatewayOauthConfig, GatewayRuntimeHandle,
};
use crate::dispatch::upstream::pool::UpstreamPool;
use crate::output::OutputFormat;
use crate::registry::ToolRegistry;

pub(crate) async fn build_manager(
    config: &LabConfig,
    discover_upstreams: bool,
) -> Result<Arc<GatewayManager>> {
    build_manager_admitted(config, discover_upstreams, || {
        #[cfg(target_os = "linux")]
        {
            let paths = crate::installation::InstallationPaths::resolve()
                .context("resolve local gateway installation ownership")?;
            crate::update_drain::external_local::ensure_owner(&paths)
                .context("establish local gateway process ownership")?;
        }
        Ok(())
    })
    .await
}

async fn build_manager_admitted(
    config: &LabConfig,
    discover_upstreams: bool,
    admit: impl FnOnce() -> Result<()> + Send,
) -> Result<Arc<GatewayManager>> {
    // Local manager construction itself opens persistent stores. Establish
    // process-lifetime ownership before config/OAuth/SQLite/runtime work,
    // rather than at runner checkout or when a command finally executes.
    // Explicit remote and Team-authoritative routes never construct this
    // local manager and are not redirected here by an admission refusal.
    admit()?;
    let auth_config = resolve_auth_for_config(config)?;
    let upstream_oauth_key = std::env::var("LABBY_OAUTH_ENCRYPTION_KEY").ok();
    let upstream_oauth_runtime = crate::oauth::upstream::runtime::build_upstream_oauth_runtime(
        &config.upstream,
        &auth_config,
        upstream_oauth_key.as_deref(),
    )
    .await?;
    build_manager_with_upstream_oauth_runtime(config, discover_upstreams, upstream_oauth_runtime)
        .await
}

async fn build_manager_with_upstream_oauth_runtime(
    config: &LabConfig,
    discover_upstreams: bool,
    upstream_oauth_runtime: Option<crate::oauth::upstream::runtime::UpstreamOauthRuntime>,
) -> Result<Arc<GatewayManager>> {
    let runtime = GatewayRuntimeHandle::default();
    let usage_store = if crate::config::usage_telemetry_enabled() {
        match labby_gateway::usage::UsageStore::open(crate::config::usage_db_path()?).await {
            Ok(store) => Some(Arc::new(store)),
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "failed to open gateway usage store; usage telemetry disabled for this run"
                );
                None
            }
        }
    } else {
        None
    };
    let task_route_store = match labby_gateway::upstream::pool::TaskRouteStore::open(
        crate::config::task_routes_db_path()?,
    )
    .await
    {
        Ok(store) => Some(Arc::new(store)),
        Err(error) => {
            tracing::error!(error = %error, "task route store unavailable; MCP task creation will fail closed");
            None
        }
    };
    if discover_upstreams {
        // Seed lazily (mirroring `serve`): catalog entries come from config
        // without spawning any upstream processes. Connections are made on
        // demand via the manager's `ensure_*_runtime_ready` paths, so one-shot
        // CLI commands only spawn the upstreams they actually touch.
        let mut pool_builder = UpstreamPool::new()
            .with_request_timeout(config.upstream_request_timeout())
            .with_relay_timeout(config.upstream_relay_timeout())
            .with_in_process_connector(crate::composition::in_process_connector())
            .with_usage_store(usage_store.clone());
        if let Some(store) = &task_route_store {
            pool_builder = pool_builder.with_task_route_store(Arc::clone(store));
        }
        if let Some(rt) = &upstream_oauth_runtime {
            pool_builder = pool_builder.with_oauth_client_cache(rt.cache.clone());
        }
        let pool = Arc::new(pool_builder);
        pool.seed_lazy_upstreams(&config.upstream).await;
        runtime.swap(Some(pool)).await;
    }

    let config_path = config_toml_path()?;
    let live_config = Arc::new(std::sync::RwLock::new(config.clone()));
    let store: Arc<dyn labby_gateway::gateway::config_store::GatewayConfigStore> = Arc::new(
        LabConfigStore::new(Arc::clone(&live_config), config_path.clone())
            .with_service_clients(SharedServiceClients::from_env()),
    );
    let registry: Arc<dyn labby_gateway::gateway::service_registry::GatewayServiceRegistry> =
        Arc::new(filtered_builtin_service_registry(config));

    let manager = GatewayManager::from_config(
        GatewayManagerConfig {
            config_path,
            store,
            registry,
            // Must match `cli/serve.rs`: `new_base_pool` now propagates this
            // into every pool the manager builds, so leaving it `None` here
            // means any manager-built pool on the CLI path silently loses
            // in-process peer support (review finding on lab-48z4k).
            in_process_connector: Some(crate::composition::in_process_connector()),
            oauth: upstream_oauth_runtime.map(|rt| GatewayOauthConfig {
                managers: rt.managers,
                cache: rt.cache,
                sqlite: rt.sqlite,
                key: rt.key,
                redirect_uri: rt.redirect_uri,
            }),
            resource_registry: None,
            usage_store: usage_store.clone(),
            task_route_store: task_route_store.clone(),
            code_mode_app_state: Default::default(),
            execution_capability_provider: Some(
                crate::dispatch::execution_catalog::CanonicalExecutionCatalogProvider::production()
                    .map_err(anyhow::Error::from)?,
            ),
        },
        runtime,
    )?;
    #[cfg(feature = "skills")]
    let manager = manager.with_code_mode_skill_provider(Arc::new(
        crate::skills::code_mode::CanonicalCodeModeSkillProvider,
    ));
    let manager = Arc::new(manager);
    // Persisted config can fail gateway validation (for example a stdio
    // `command` outside the spawn allowlist). Propagate the typed `ToolError`
    // so `--json` callers get the shared `invalid_param` envelope with the
    // remediation text instead of a panic; `cli/serve.rs` reports the same
    // failure the same way.
    manager
        .try_seed_config(config.to_gateway_config())
        .await
        .context("loaded gateway config failed validation")?;
    install_gateway_manager(Arc::clone(&manager));
    Ok(manager)
}

fn filtered_builtin_service_registry(config: &LabConfig) -> ToolRegistry {
    crate::registry::filter_built_in_upstream_apis(
        crate::registry::build_default_registry(),
        config.services.built_in_upstream_apis_enabled,
    )
}

/// Per-invocation gateway CLI context: the selected Team authority plus a
/// local `GatewayManager` that is only built when a local-only path needs it.
///
/// Gateway *actions* (`gateway.list`, `gateway.add`, `gateway.loadout.*`,
/// `gateway.protected_route.*`, and so on) are dispatched exclusively through
/// the authoritative `labby serve` daemon by `dispatch_gateway_action` (see
/// `gateway/dispatch.rs`); when no daemon is reachable they fail
/// closed with `daemon_unavailable` and never fall back to a local manager,
/// because a one-shot local manager has no authenticated caller or selected
/// Team and would turn a failed authority lookup into installation-wide
/// access. `team_id` carries the `--team-id` selection so those dispatches can
/// attach the `x-labby-team-id` header.
///
/// The lazy local manager remains for the two paths that still run locally:
/// `code run` (falls back to the CLI's own `CodeModeBroker` only when
/// opportunistic daemon detection finds nothing or the remote Code Mode call
/// fails without an explicitly configured server), and `server list` (answers
/// from the daemon when one is reachable and otherwise reads local config,
/// including when a non-explicit daemon's response does not decode). No other
/// gateway subcommand builds the local manager. Building `GatewayManager`
/// unconditionally up front has real side effects regardless of whether it is
/// ever used: it opens (and creates, if absent) `$LABBY_HOME/auth.db` for the
/// upstream OAuth credential store. Deferring it keeps that cost
/// pay-for-what-you-use.
pub(crate) struct LazyGatewayManager<'a> {
    config: &'a LabConfig,
    discover_upstreams: bool,
    team_id: Option<String>,
    cell: tokio::sync::OnceCell<Arc<GatewayManager>>,
}

impl<'a> LazyGatewayManager<'a> {
    pub(crate) fn new(
        config: &'a LabConfig,
        discover_upstreams: bool,
        team_id: Option<&str>,
    ) -> Self {
        Self {
            config,
            discover_upstreams,
            team_id: team_id.map(str::to_owned),
            cell: tokio::sync::OnceCell::new(),
        }
    }

    /// The Team authority selected with `--team-id`, if any.
    pub(crate) fn team_id(&self) -> Option<&str> {
        self.team_id.as_deref()
    }

    /// Build (on first call) or return the already-built local manager.
    pub(crate) async fn get(&self) -> Result<Arc<GatewayManager>> {
        self.cell
            .get_or_try_init(|| build_manager(self.config, self.discover_upstreams))
            .await
            .cloned()
    }

    /// The manager if `get()` was ever called successfully, without
    /// triggering a build. Used at exit to skip the upstream-pool drain
    /// entirely when the local manager was never actually constructed.
    pub(crate) fn built(&self) -> Option<Arc<GatewayManager>> {
        self.cell.get().cloned()
    }
}

pub async fn run(
    args: GatewayArgs,
    format: OutputFormat,
    config: &LabConfig,
    team_id: Option<&str>,
) -> Result<ExitCode> {
    let discover_upstreams = !(matches!(
        &args.command,
        GatewayCommand::Mcp(GatewayMcpArgs {
            command: GatewayMcpCommand::List
                | GatewayMcpCommand::Enable(_)
                | GatewayMcpCommand::Disable(_)
                | GatewayMcpCommand::Restart(_)
                | GatewayMcpCommand::Cleanup(_)
                | GatewayMcpCommand::Auth(GatewayMcpAuthArgs {
                    command: GatewayMcpAuthCommand::Status(_) | GatewayMcpAuthCommand::Clear(_),
                }),
        })
    ) || matches!(&args.command, GatewayCommand::ProtectedRoute(_)));
    let lazy_manager = LazyGatewayManager::new(config, discover_upstreams, team_id);
    // Race the command against SIGINT/SIGTERM so the drain below also runs
    // when the invocation is killed externally (e.g. `timeout 100s labby
    // code run ...` SIGTERMs at the deadline). Without this the
    // default signal disposition kills the process before the drain and
    // orphans spawned stdio upstream children.
    let result = tokio::select! {
        // GatewayCommand contains large clap subcommands. Keep the parsed
        // command on the heap while the async dispatcher runs so one-shot CLI
        // invocations do not reserve a large stack frame.
        result = dispatch_command(&lazy_manager, config, Box::new(args), format) => result,
        code = shutdown_signal() => Ok(ExitCode::from(code)),
    };
    // INVARIANT: drain the upstream pool before the one-shot CLI exits, but
    // only if a local manager was ever actually built -- if every dispatch
    // went through the live daemon, there's no local pool to drain.
    if let Some(manager) = lazy_manager.built()
        && let Some(pool) = manager.current_pool().await
    {
        pool.drain_for_swap("gateway.cli.exit").await;
    }
    result
}

/// Resolve with the conventional exit code (128 + signum) when SIGINT or
/// SIGTERM arrives.
async fn shutdown_signal() -> u8 {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        let sigterm_recv = async {
            match sigterm.as_mut() {
                Some(sig) => {
                    sig.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => 130,
            () = sigterm_recv => 143,
        }
    }
    #[cfg(not(unix))]
    {
        let _unused = tokio::signal::ctrl_c().await;
        130
    }
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use clap::CommandFactory;
    use clap::Parser;

    use crate::cli::{Cli, Command};
    use crate::config::{
        LabConfig, UpstreamConfig, UpstreamOauthConfig, UpstreamOauthMode,
        UpstreamOauthRegistration,
    };
    use crate::oauth::upstream::encryption::load_key;
    use crate::oauth::upstream::runtime::build_upstream_oauth_runtime_from_parts;

    use super::{
        GatewayCommand, GatewayEnrichCommand, GatewayUsageCommand,
        build_manager_with_upstream_oauth_runtime,
    };

    #[test]
    fn gateway_cli_parser_accepts_expected_commands() {
        Cli::command().debug_assert();

        assert!(Cli::try_parse_from(["lab", "server", "list"]).is_ok());
        assert!(Cli::try_parse_from(["lab", "server", "get", "fixture-http"]).is_ok());
        assert!(Cli::try_parse_from(["lab", "server", "test", "fixture-http"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "lab",
                "server",
                "add",
                "fixture-http",
                "--url",
                "http://127.0.0.1:8791",
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "lab",
                "server",
                "set",
                "fixture-http",
                "--proxy-resources",
                "true",
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["lab", "server", "remove", "fixture-http"]).is_ok());
        assert!(Cli::try_parse_from(["lab", "server", "import", "--all", "--yes"]).is_ok());
        assert!(Cli::try_parse_from(["lab", "server", "discover", "--explain"]).is_ok());
        assert!(Cli::try_parse_from(["lab", "server", "import", "--all", "--dry-run"]).is_ok());
        assert!(Cli::try_parse_from(["lab", "gateway", "reload"]).is_ok());
        assert!(
            Cli::try_parse_from(["lab", "server", "auth", "login", "fixture-http", "--wait",])
                .is_ok()
        );
        assert!(
            Cli::try_parse_from(["lab", "server", "auth", "login", "fixture-http", "--wait",])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["lab", "server", "auth", "status", "fixture-http",]).is_ok());
        assert!(Cli::try_parse_from(["lab", "server", "auth", "logout", "fixture-http",]).is_ok());
        assert!(Cli::try_parse_from(["lab", "server", "status",]).is_ok());
        assert!(Cli::try_parse_from(["lab", "gateway", "sessions", "list",]).is_ok());
        assert!(Cli::try_parse_from(["lab", "server", "enable", "fixture-http",]).is_ok());
        assert!(
            Cli::try_parse_from(["lab", "server", "restart", "fixture-http", "--aggressive",])
                .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "lab",
                "server",
                "disable",
                "fixture-http",
                "--cleanup",
                "--aggressive",
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["lab", "server", "cleanup", "fixture-http", "--aggressive",])
                .is_ok()
        );
        // Cloudflare-parity: only `code run` survives. Discovery stays
        // inside the Code Mode runtime.
        assert!(
            Cli::try_parse_from([
                "lab",
                "code",
                "search",
                "--code",
                "async () => tools.slice(0, 3)",
            ])
            .is_err(),
            "`code search` was removed per spec — only `code run` is supported"
        );
        assert!(Cli::try_parse_from(["lab", "code", "schema", "github::search_issues"]).is_err());
        assert!(
            Cli::try_parse_from([
                "lab",
                "code",
                "run",
                "--code",
                "await callTool(\"github::search_issues\", {query:\"repo\"})",
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["lab", "code", "run", "--file", "snippet.js",]).is_ok());
        assert!(
            Cli::try_parse_from(["lab", "code", "hints", "preview", "--upstream", "github"])
                .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "lab",
                "code",
                "hints",
                "preview",
                "--all",
                "--provider",
                "codex",
                "--max-upstreams",
                "5",
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "lab",
                "code",
                "hints",
                "apply",
                "--upstream",
                "github",
                "--hint",
                "search repositories",
                "--metadata-hash",
                "abc123",
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["lab", "skill", "source", "list"]).is_ok());
        assert!(
            Cli::try_parse_from(["lab", "skill", "source", "list", "--upstream", "axon"]).is_ok()
        );
        assert!(Cli::try_parse_from(["lab", "skill", "source", "trust", "axon", "--yes"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "lab",
                "skill",
                "source",
                "exposure",
                "set",
                "axon",
                "--pattern",
                "review-*",
                "--pattern",
                "deploy"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["lab", "loadout", "list"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "lab",
                "loadout",
                "add",
                "ops",
                "--upstream",
                "axon",
                "--service",
                "device",
                "--code-mode"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["lab", "loadout", "set", "ops", "--expose-skills", "false"])
                .is_ok()
        );
        assert!(Cli::try_parse_from(["lab", "loadout", "remove", "ops"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "lab",
                "loadout",
                "set",
                "ops",
                "--expose-skills",
                "false",
                "--stage-for-restart",
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["lab", "loadout", "remove", "ops", "--stage-for-restart",])
                .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "lab",
                "route",
                "add",
                "ops",
                "--public-host",
                "mcp.example.com",
                "--public-path",
                "/ops",
                "--loadout",
                "operations",
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["lab", "route", "remove", "ops", "--stage-for-restart",]).is_ok()
        );
        assert!(Cli::try_parse_from(["lab", "gateway", "usage", "metrics"]).is_ok());
        assert!(Cli::try_parse_from(["lab", "gateway", "usage", "calls", "--limit", "10"]).is_ok());
    }

    #[test]
    fn gateway_cli_rejects_shared_oauth_subject_override() {
        let error = Cli::try_parse_from([
            "lab",
            "server",
            "auth",
            "login",
            "--no-browser",
            "fixture-http",
            "--subject",
            "private-subject-marker",
        ])
        .expect_err("shared gateway OAuth must not expose a subject override");

        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    #[test]
    fn gateway_enrich_apply_parser_captures_approval_args() {
        let cli = Cli::try_parse_from([
            "lab",
            "code",
            "hints",
            "apply",
            "--upstream",
            "github",
            "--hint",
            "search repositories",
            "--metadata-hash",
            "abc123",
            "--yes",
        ])
        .expect("gateway enrich apply parses");

        let Command::Gateway(args) = cli.command.into_operation() else {
            panic!("expected gateway command");
        };
        let GatewayCommand::Enrich(args) = args.command else {
            panic!("expected gateway enrich command");
        };
        let Some(GatewayEnrichCommand::Apply(args)) = args.command else {
            panic!("expected gateway enrich apply command");
        };

        assert_eq!(args.upstream, "github");
        assert_eq!(args.hint, "search repositories");
        assert_eq!(args.metadata_hash, "abc123");
        assert!(args.yes);
    }

    #[test]
    fn gateway_enrich_preview_parser_captures_approval_args() {
        let cli = Cli::try_parse_from([
            "lab",
            "code",
            "hints",
            "preview",
            "--upstream",
            "github",
            "--provider",
            "codex",
            "--yes",
        ])
        .expect("gateway enrich preview parses");

        let Command::Gateway(args) = cli.command.into_operation() else {
            panic!("expected gateway command");
        };
        let GatewayCommand::Enrich(args) = args.command else {
            panic!("expected gateway enrich command");
        };

        assert!(args.command.is_none());
        assert_eq!(args.upstreams, vec!["github"]);
        assert_eq!(args.provider, "codex");
        assert!(args.yes);
    }

    #[test]
    fn gateway_usage_metrics_parses_complete_window_filters() {
        let cli = Cli::try_parse_from([
            "lab",
            "gateway",
            "usage",
            "metrics",
            "--upstream",
            "github",
            "--tool",
            "github::search_repos",
            "--actor",
            "codex",
            "--outcome",
            "failed",
            "--search",
            "timeout",
            "--bucket-count",
            "24",
            "--timezone",
            "America/New_York",
            "--timezone-offset-minutes",
            "-240",
            "--include-facets",
        ])
        .expect("gateway usage metrics parses");

        let Command::Gateway(args) = cli.command.into_operation() else {
            panic!("expected gateway command");
        };
        let GatewayCommand::Usage(usage) = args.command else {
            panic!("expected gateway usage command");
        };
        let GatewayUsageCommand::Metrics(metrics) = usage.command else {
            panic!("expected gateway usage metrics command");
        };

        assert_eq!(metrics.upstream.as_deref(), Some("github"));
        assert_eq!(metrics.tool.as_deref(), Some("github::search_repos"));
        assert_eq!(metrics.actor.as_deref(), Some("codex"));
        assert_eq!(metrics.outcome.as_deref(), Some("failed"));
        assert_eq!(metrics.search.as_deref(), Some("timeout"));
        assert_eq!(metrics.bucket_count, Some(24));
        assert_eq!(metrics.timezone.as_deref(), Some("America/New_York"));
        assert_eq!(metrics.timezone_offset_minutes, Some(-240));
        assert!(metrics.include_facets);
    }

    #[test]
    fn gateway_usage_calls_parses_filters_and_cursor() {
        let cli = Cli::try_parse_from([
            "lab",
            "gateway",
            "usage",
            "calls",
            "--upstream",
            "github",
            "--tool",
            "github::search_repos",
            "--actor",
            "codex",
            "--outcome",
            "failed",
            "--search",
            "timeout",
            "--limit",
            "50",
            "--cursor",
            "1000:42",
            "--include-total",
        ])
        .expect("gateway usage calls parses");

        let Command::Gateway(args) = cli.command.into_operation() else {
            panic!("expected gateway command");
        };
        let GatewayCommand::Usage(usage) = args.command else {
            panic!("expected gateway usage command");
        };
        let GatewayUsageCommand::Calls(calls) = usage.command else {
            panic!("expected gateway usage calls command");
        };

        assert_eq!(calls.upstream.as_deref(), Some("github"));
        assert_eq!(calls.tool.as_deref(), Some("github::search_repos"));
        assert_eq!(calls.actor.as_deref(), Some("codex"));
        assert_eq!(calls.outcome.as_deref(), Some("failed"));
        assert_eq!(calls.search.as_deref(), Some("timeout"));
        assert_eq!(calls.limit, Some(50));
        assert_eq!(calls.cursor.as_deref(), Some("1000:42"));
        assert!(calls.include_total);
        assert_eq!(calls.offset, None);
    }

    #[test]
    fn gateway_add_defaults_resource_proxying_on() {
        let cli = Cli::try_parse_from([
            "lab",
            "server",
            "add",
            "fixture-http",
            "--url",
            "http://127.0.0.1:8791",
        ])
        .expect("gateway add parses");

        let Command::Gateway(args) = cli.command.into_operation() else {
            panic!("expected gateway command");
        };
        let GatewayCommand::Add(args) = args.command else {
            panic!("expected gateway add command");
        };

        assert!(args.proxy_resources);
    }

    #[test]
    fn gateway_add_allows_resource_proxying_opt_out() {
        let cli = Cli::try_parse_from([
            "lab",
            "server",
            "add",
            "fixture-http",
            "--url",
            "http://127.0.0.1:8791",
            "--proxy-resources",
            "false",
        ])
        .expect("gateway add parses");

        let Command::Gateway(args) = cli.command.into_operation() else {
            panic!("expected gateway command");
        };
        let GatewayCommand::Add(args) = args.command else {
            panic!("expected gateway add command");
        };

        assert!(!args.proxy_resources);
    }

    #[tokio::test]
    async fn gateway_cli_manager_wires_upstream_oauth_runtime() {
        let dir = tempfile::tempdir().expect("tempdir");
        // The manager opens its stores under the installation root. Without
        // this they land in the home of whoever runs the tests.
        let home = dir
            .path()
            .canonicalize()
            .expect("canonical home")
            .join("labby-home");
        std::fs::create_dir(&home).expect("create home");
        let _home_guard = crate::dispatch::helpers::TestLabHomeGuard::set(home.clone());
        let config = LabConfig {
            upstream: vec![UpstreamConfig {
                secret_env: Default::default(),
                display_name: None,
                lifecycle: None,
                name: "axon".to_string(),
                enabled: true,
                priority: 1.0,
                url: Some("https://axon.example.com/mcp".to_string()),
                transport: None,
                socket_path: None,
                headers: Default::default(),
                headers_env: Default::default(),
                agent_host_url: None,
                bearer_token_env: None,
                command: None,
                args: Vec::new(),
                env: std::collections::BTreeMap::new(),
                proxy_resources: true,
                proxy_prompts: true,
                expose_tools: None,
                expose_resources: None,
                expose_prompts: None,
                proxy_skills: false,
                proxy_apps: false,
                share_with_members: false,
                expose_skills: None,
                code_mode_hint: None,
                oauth: Some(UpstreamOauthConfig {
                    mode: UpstreamOauthMode::AuthorizationCodePkce,
                    registration: UpstreamOauthRegistration::Dynamic,
                    scopes: None,
                    credential: Default::default(),
                    additional_endpoint_origins: vec![],
                    prefer_client_metadata_document: None,
                }),
                imported_from: None,
            }],
            ..LabConfig::default()
        };
        let sqlite = labby_auth::sqlite::SqliteStore::open(dir.path().join("auth.sqlite"))
            .await
            .expect("sqlite store");
        let key_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [9_u8; 32]);
        let key = load_key(&key_b64).expect("encryption key");
        let oauth_runtime = build_upstream_oauth_runtime_from_parts(
            &config.upstream,
            sqlite,
            key,
            "https://lab.example.com/auth/upstream/callback".to_string(),
        );

        // Building a real manager runs `LabConfigStore::set_process_code_mode_enabled`,
        // which writes the process-wide Code Mode atomic. Hold the same lock the
        // Code Mode tests use so this does not clobber their setting mid-run —
        // `cargo test` runs these in parallel. The guard also restores the
        // previous value on drop.
        let _code_mode_guard = crate::config::process_code_mode_test_guard();
        let manager = build_manager_with_upstream_oauth_runtime(&config, true, Some(oauth_runtime))
            .await
            .expect("build gateway manager");

        assert!(
            manager.upstream_oauth_manager("axon").is_some(),
            "gateway CLI manager must register OAuth managers for OAuth upstreams"
        );
        assert!(
            manager.oauth_client_cache().is_some(),
            "gateway CLI manager must install an OAuth client cache for Code Mode and upstream calls"
        );
        assert!(
            home.join("task-routes.db").exists(),
            "the manager's stores must stay in the isolated home"
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "gateway/local_owner_tests.rs"]
mod local_owner_tests;
