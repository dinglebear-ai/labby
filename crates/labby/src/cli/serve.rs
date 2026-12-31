//! `labby serve` — start the MCP server.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use labby_auth::config::AuthMode;
use rmcp::ServiceExt;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
#[cfg(feature = "gateway")]
use tokio::sync::mpsc;

use crate::access::AccessRuntime;
use crate::api::AppState;
use crate::config::{
    LabConfig, access_db_path, config_toml_path, dotenv_path, heal_env_file_permissions,
    resolve_auth_for_config,
};
#[cfg(feature = "gateway")]
use crate::dispatch::clients::SharedServiceClients;
#[cfg(feature = "gateway")]
use crate::dispatch::gateway::config_store::LabConfigStore;
#[cfg(feature = "gateway")]
use crate::dispatch::gateway::install_gateway_manager;
#[cfg(feature = "gateway")]
use crate::dispatch::gateway::manager::{
    GatewayManager, GatewayManagerConfig, GatewayOauthConfig, GatewayRuntimeHandle,
};
#[cfg(feature = "gateway")]
use crate::dispatch::gateway::types::CatalogChangeNotifier;
use crate::http_connections::{
    BoundedListener, ConnectionLimits, LoggedTcpListener, bounded_service_with_drain,
};
use crate::mcp::peers::PeerNotifier;
use crate::mcp::server::LabMcpServer;
use crate::output::theme::{CliTheme, ColorPolicy, RenderContext, RenderEnv};
use crate::registry::{ToolRegistry, build_default_registry};
#[cfg(unix)]
use crate::unix_listener;

mod port_holder;
#[cfg(unix)]
mod stop_gate;

#[cfg(unix)]
type HostedUnixConfig = unix_listener::UnixListenerConfig;
#[cfg(not(unix))]
#[derive(Debug, Clone)]
struct HostedUnixConfig;

/// Aurora theme for `serve` startup banners. These print before the CLI
/// `--color` flag is in scope, so resolve styling from the environment
/// (`NO_COLOR`, stderr TTY) with the default `Auto` policy.
fn stderr_theme() -> CliTheme {
    CliTheme::from_context(RenderContext::from_policy(
        ColorPolicy::Auto,
        RenderEnv::stderr(),
    ))
}

/// Transport choices for `labby serve`.
#[derive(Debug, Clone, Copy, ValueEnum)]
#[value(rename_all = "lowercase")]
pub enum Transport {
    /// stdin/stdout framing (available via `labby mcp`).
    Stdio,
    /// HTTP transport (default) — requires `LABBY_MCP_HTTP_TOKEN` or OAuth when exposed remotely.
    Http,
    /// Streamable HTTP served over a Unix-domain socket.
    #[value(name = "unix_socket", alias = "unix-socket")]
    UnixSocket,
}

#[derive(Debug, Subcommand)]
pub enum ServeCommand {
    /// Run the MCP server over stdio instead of the default HTTP transport.
    Mcp(McpArgs),
}

#[derive(Debug, Args)]
pub struct McpArgs {
    /// Confirm that MCP should run over stdio.
    #[arg(long)]
    pub stdio: bool,
}

/// `labby mcp` arguments.
#[derive(Debug, Args)]
pub struct McpServeArgs {
    /// Enable private session messaging on this stdio connection.
    #[arg(long)]
    pub agent_messages: bool,
    /// Push this connection's Labby notices through Claude Code Channels.
    #[arg(long)]
    pub claude_channel: bool,
    /// Leave Labby's bundled skills out of `skills/list` because this client
    /// already has them installed locally (for example from the Labby plugin).
    /// They stay readable by URI. Plugins set the environment variable, which
    /// older binaries ignore.
    #[arg(long, env = "LABBY_MCP_NO_BUNDLED_SKILLS", value_parser = clap::builder::BoolishValueParser::new())]
    pub no_bundled_skills: bool,
    /// Comma- or space-separated list of services to enable. Empty = all.
    #[arg(long, value_delimiter = ',')]
    pub services: Vec<String>,
    /// Override the log filter level for this process.
    /// Sets `LABBY_LOG=labby=<level>,warn` before tracing init.
    /// Example: `--log-level debug`
    #[arg(long)]
    pub log_level: Option<String>,
}

/// `labby serve` arguments.
#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Enable private session messaging on authenticated TCP MCP.
    #[arg(long)]
    pub agent_messages: bool,
    /// Enable MCP Events webhook subscriptions on the HTTP MCP route. Poll and
    /// push streams are on for any authenticated HTTP daemon without it.
    #[arg(long)]
    pub mcp_events: bool,
    #[arg(skip)]
    pub(crate) claude_channel: bool,
    #[arg(skip)]
    pub(crate) no_bundled_skills: bool,
    /// Check daily for verified updates and exit after installation so a supervisor can restart Labby (macOS Apple Silicon).
    #[arg(long)]
    pub auto_update: bool,
    /// Keep the serving process running and stage verified automatic updates without activating them.
    #[arg(long, requires = "auto_update")]
    pub stage_updates: bool,
    /// Comma- or space-separated list of services to enable. Empty = all.
    #[arg(long, value_delimiter = ',')]
    pub services: Vec<String>,
    /// Legacy transport selector. Prefer `labby serve` for HTTP and `labby mcp` for stdio.
    #[arg(long, value_enum, hide = true)]
    pub transport: Option<Transport>,
    /// Bind host for the HTTP transport.
    #[arg(long)]
    pub host: Option<String>,
    /// Bind port for the HTTP transport.
    #[arg(long)]
    pub port: Option<u16>,
    /// Override the log filter level for this process.
    /// Sets `LABBY_LOG=labby=<level>,warn` before tracing init.
    /// Example: `--log-level debug`
    #[arg(long)]
    pub log_level: Option<String>,
    #[command(subcommand)]
    pub command: Option<ServeCommand>,
}

/// Run the top-level `labby mcp` stdio shortcut.
pub async fn run_mcp(
    args: McpServeArgs,
    config: &LabConfig,
    stderr_format: crate::output::OutputFormat,
) -> Result<ExitCode> {
    run(
        ServeArgs {
            mcp_events: false,
            agent_messages: args.agent_messages,
            claude_channel: args.claude_channel,
            no_bundled_skills: args.no_bundled_skills,
            auto_update: false,
            stage_updates: false,
            services: args.services,
            transport: Some(Transport::Stdio),
            host: None,
            port: None,
            log_level: args.log_level,
            command: None,
        },
        config,
        stderr_format,
    )
    .await
}

#[cfg(feature = "skills")]
fn bootstrap_skill_library(
    config: &LabConfig,
) -> Result<Arc<crate::dispatch::skill_library::ProcessSkillLibraryRuntime>> {
    use crate::dispatch::skill_library::blocking::BoundedBlockingExecutor;
    use crate::dispatch::skill_library::dispatch::{
        ArtifactFirstPartyProjection, GenerationProjection, SkillLibraryService,
    };
    use crate::skills::registry::{
        GenerationSeed, first_party_generation_manager, initialize_first_party_generation_manager,
    };

    let artifacts_root = labby_runtime::lab_home().join("artifacts");
    let store = Arc::new(
        labby_runtime::artifacts::ArtifactStore::new(&artifacts_root)
            .context("open Skill Library Artifact store")?,
    );
    let snapshot = store
        .library_snapshot()
        .context("load Skill Library metadata")?;
    let sources = crate::dispatch::artifact_sources::admit_host_sources(config);
    sources.warn_rejections();
    let imports = configure_skill_library_imports(&sources, &artifacts_root)?;
    let blocking = BoundedBlockingExecutor::new(8, Duration::from_secs(2), Duration::from_secs(30))
        .map_err(|_| anyhow::anyhow!("invalid Skill Library blocking executor configuration"))?;
    initialize_first_party_generation_manager(GenerationSeed {
        version: snapshot.version,
        active_digest: snapshot.active_generation_digest.clone(),
    })
    .map_err(|_| {
        anyhow::anyhow!(
            "first-party Skill generation was initialized before persisted Skill Library state"
        )
    })?;
    let manager = first_party_generation_manager();
    let projection: Arc<dyn GenerationProjection<crate::skills::registry::FirstPartyGeneration>> =
        Arc::new(ArtifactFirstPartyProjection::default());
    let coordinator = Arc::new(manager.activation_coordinator(snapshot.version));
    coordinator
        .reconcile_prepared(snapshot.version, || {
            projection.prepare(&store, &snapshot, None)
        })
        .context("build persisted Skill Library generation")?;
    tracing::info!(
        subsystem = "startup",
        phase = "artifacts.ready",
        library_version = snapshot.version,
        active_skill_count = snapshot
            .records
            .values()
            .filter(|record| record.active_revision_id.is_some() && !record.archived)
            .count(),
        "persisted Skill Library generation ready"
    );
    let service = Arc::new(SkillLibraryService::new(
        store,
        blocking,
        coordinator,
        projection,
    ));
    let runtime =
        Arc::new(crate::dispatch::skill_library::ProcessSkillLibraryRuntime { service, imports });
    crate::dispatch::skill_library::install_process_runtime(Arc::clone(&runtime))
        .map_err(|_| anyhow::anyhow!("Skill Library runtime was already initialized"))?;

    Ok(runtime)
}

#[cfg(feature = "skills")]
fn configure_skill_library_imports(
    sources: &crate::dispatch::artifact_sources::HostArtifactSources<'_>,
    artifacts_root: &Path,
) -> Result<Arc<crate::dispatch::skill_library::import::ImportCoordinator>> {
    crate::dispatch::skill_library::import::ImportCoordinator::from_admitted_sources(
        sources,
        &artifacts_root.join("acquisition"),
        &|name| std::env::var_os(name),
    )
    .map(Arc::new)
    .context("configure Skill Library exact-source adapters")
}

#[cfg(feature = "skills")]
fn bootstrap_selected_skill_library_with<T>(
    registry: &ToolRegistry,
    health: &crate::runtime_health::SubsystemHealth,
    bootstrap: impl FnOnce() -> Result<T>,
) -> Option<T> {
    if registry.service("artifacts").is_none() {
        return None;
    }

    match bootstrap() {
        Ok(runtime) => Some(runtime),
        Err(error) => {
            // Skill Library persistence is an optional subsystem from the daemon's
            // point of view. A corrupt/truncated/forward-schema state file must not
            // take down the public MCP endpoint, gateway controls, or operator UI.
            // Keep the detailed cause in operator logs while transport surfaces see
            // only the stable service_unavailable contract. `Display` on an
            // anyhow error is only the outermost context, so log and record the
            // full cause chain; `/ready` and doctor project the recorded state.
            let detail = crate::runtime_health::error_chain(error.as_ref());
            health.record_degraded(crate::runtime_health::ARTIFACTS_UNAVAILABLE, detail.clone());
            tracing::error!(
                subsystem = "startup",
                phase = "artifacts.degraded",
                error = %detail,
                "Skill Library bootstrap failed; continuing with Artifact services unavailable"
            );
            None
        }
    }
}

/// Run the serve subcommand.
pub fn run(
    args: ServeArgs,
    config: &LabConfig,
    stderr_format: crate::output::OutputFormat,
) -> impl Future<Output = Result<ExitCode>> {
    // Keep the long-lived server future off the CLI and stdio shortcut frames.
    // Those frames remain on the main thread during MCP initialization, which
    // must leave room for the protocol decoder on a one-mebibyte stack.
    Box::pin(run_server(
        args,
        config,
        CliTheme::from_context(stderr_format.render_context()),
    ))
}

async fn initialize_selected_file_stash_runtime(
    registry: &ToolRegistry,
    config: &LabConfig,
    health: &crate::runtime_health::SubsystemHealth,
    defer_janitor: bool,
    drain: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
) -> Arc<crate::file_stash::FileStashRuntime> {
    if registry.service("stash").is_none() {
        return Arc::new(crate::file_stash::FileStashRuntime::blocked());
    }
    match crate::config::file_stash_root_path(config) {
        Ok(root) => {
            let runtime = Arc::new(
                crate::file_stash::FileStashRuntime::initialize_with_preferences_deferred_and_drain(
                    root,
                    config.file_stash.clone(),
                    drain,
                )
                .await
                .with_public_url(config.public_urls().app.as_deref()),
            );
            if !defer_janitor {
                runtime.start_janitor();
            }
            if let crate::file_stash::FileStashStatus::Blocked(reason) = runtime.status().await {
                health.record_degraded(
                    crate::runtime_health::FILE_STASH_UNAVAILABLE,
                    format!("File Stash runtime is blocked: {reason:?}"),
                );
            }
            runtime
        }
        Err(error) => {
            let detail = format!("File Stash state root could not be resolved: {error}");
            health.record_degraded(
                crate::runtime_health::FILE_STASH_UNAVAILABLE,
                detail.clone(),
            );
            tracing::warn!(error = %error, "file stash runtime unavailable: state root could not be resolved");
            Arc::new(crate::file_stash::FileStashRuntime::blocked())
        }
    }
}

async fn run_server(
    args: ServeArgs,
    config: &LabConfig,
    oauth_theme: CliTheme,
) -> Result<ExitCode> {
    #[cfg(not(feature = "gateway"))]
    let _ = oauth_theme;
    if args.auto_update {
        crate::self_update::require_macos()?;
        if matches!(args.transport, Some(Transport::Stdio)) || args.command.is_some() {
            anyhow::bail!("--auto-update requires a supervised hosted server, not stdio");
        }
    }
    let transport = resolve_transport(
        args.transport,
        args.command.as_ref(),
        std::env::var("LABBY_MCP_TRANSPORT").ok(),
        config.mcp.transport.as_deref(),
    )?;
    if args.mcp_events && !(cfg!(feature = "gateway") && matches!(transport, Transport::Http)) {
        anyhow::bail!("--mcp-events requires the gateway feature and the HTTP transport");
    }
    if args.agent_messages
        && !(cfg!(feature = "gateway") && matches!(transport, Transport::Http | Transport::Stdio))
    {
        anyhow::bail!(
            "--agent-messages requires the gateway feature and authenticated TCP or local stdio"
        );
    }
    if args.claude_channel
        && !(cfg!(feature = "gateway")
            && matches!(transport, Transport::Stdio)
            && config.code_mode.enabled)
    {
        anyhow::bail!(
            "--claude-channel requires stdio with the gateway feature and Code Mode enabled for inbox controls"
        );
    }
    tracing::info!(
        subsystem = "cli",
        phase = "serve.start",
        transport = ?transport,
        requested_service_count = args.services.len(),
        "starting serve command"
    );
    // Resolve TCP-only host/port settings only for the HTTP transport. Unix
    // and stdio modes must not fail because an unrelated HTTP env value is bad.
    let (host, port) = if matches!(transport, Transport::Http) {
        let host = args
            .host
            .or_else(|| std::env::var("LABBY_MCP_HTTP_HOST").ok())
            .or_else(|| config.mcp.host.clone())
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let port = resolve_port(
            args.port,
            std::env::var("LABBY_MCP_HTTP_PORT").ok(),
            config.mcp.port,
        )?;
        (host, port)
    } else {
        ("127.0.0.1".to_string(), 8765)
    };
    let unix_listener_config = resolve_unix_listener_config(transport, &config.mcp)?;
    let peer_auth_enabled = unix_peer_auth_enabled(unix_listener_config.as_ref());
    let trusted_host_verifier =
        resolve_trusted_host_verifier(transport, unix_listener_config.as_ref(), peer_auth_enabled)?;
    let integrated_trusted_host = trusted_host_verifier.is_some();
    let config_path = config_toml_path()?;
    tracing::info!(
        subsystem = "startup",
        phase = "bootstrap.start",
        transport = ?transport,
        bind_host = %host,
        bind_port = port,
        config_path = %config_path.display(),
        requested_service_count = args.services.len(),
        "starting labby serve bootstrap"
    );
    log_inherited_app_surface_defaults(&config_path, config);
    labby_runtime::gateway_config::warn_ignored_config_keys::<LabConfig>(
        &config_path,
        crate::config::OWNED_TOP_LEVEL_KEYS,
    );
    for (key, message) in crate::config::retired_service_references(config) {
        tracing::warn!(surface = "cli", action = "config.load", key, "{message}");
    }

    crate::registry::set_runtime_built_in_upstream_apis_enabled(
        config.services.built_in_upstream_apis_enabled,
    );
    let registry = build_default_registry();
    let registry = crate::registry::filter_built_in_upstream_apis(
        registry,
        config.services.built_in_upstream_apis_enabled,
    );
    let registry = if std::env::var_os("LABBY_MCP_PROXY_AGGREGATE").as_deref()
        == Some(std::ffi::OsStr::new("1"))
        && matches!(transport, Transport::Stdio)
    {
        ToolRegistry::proxy_aggregate()
    } else {
        filter_registry(registry, &args.services)?
    };
    tracing::info!(
        subsystem = "startup",
        phase = "bootstrap.registry",
        selected_service_count = registry.services().len(),
        "service registry ready"
    );

    let stdio_mode = should_run_stdio(transport, args.command.as_ref());
    let spawn_depth = resolve_lab_spawn_depth(std::env::var("LABBY_SPAWN_DEPTH").ok());
    if args.agent_messages && stdio_recursion_guard_active(stdio_mode, spawn_depth) {
        anyhow::bail!("--agent-messages requires a direct stdio connection");
    }

    // `labby` should have exactly one canonical, long-running gateway; every
    // other invocation is a thin client to it. A stdio instance is normally
    // that canonical instance itself (self-sufficient, nothing to bridge
    // to) -- but if a real daemon is already reachable, become a pure
    // protocol bridge to it instead of standing up a second, independent
    // GatewayManager with its own config view, upstream connections, and
    // OAuth state. See `crate::live_gateway` and `crate::mcp::bridge` for the
    // full rationale; this mirrors what the `gateway` CLI subcommands
    // already do for their own dispatch.
    #[cfg(feature = "gateway")]
    if stdio_mode
        && std::env::var_os("LABBY_MCP_FORCE_STANDALONE").as_deref()
            != Some(std::ffi::OsStr::new("1"))
        && let Some(live) = crate::live_gateway::detect(config, "mcp").await?
    {
        tracing::info!(
            subsystem = "startup",
            phase = "bridge.detected",
            transport = ?transport,
            "found a live labby serve daemon; running as a thin stdio bridge to it instead of a standalone instance"
        );
        return run_stdio_bridge(
            live,
            args.claude_channel,
            args.agent_messages,
            args.no_bundled_skills,
            &config.code_mode,
        )
        .await;
    }

    // A real daemon owns the installation lifecycle before observing/opening
    // any durable access state. Thin-client stdio bridges return above and do
    // not contend with the daemon that owns this lock.
    let installation_paths = crate::installation::InstallationPaths::resolve()
        .context("resolve canonical Labby installation root")?;
    let _installation_lifecycle =
        crate::installation::InstallationLifecycleLock::acquire_daemon_as(
            &installation_paths,
            if stdio_mode { "labby mcp" } else { "labby serve" },
        )
        .map_err(|error| {
            let held = matches!(
                error,
                crate::installation::InstallationError::Locked { .. }
            );
            let error = anyhow::Error::new(error).context("acquire Labby daemon lifecycle lock");
            if held {
                error.context(
                    "another Labby process uses this installation; stop it first. A `labby mcp` that found no daemon keeps the installation until its MCP client closes; with LABBY_SERVER_URL set, that client only uses the daemon",
                )
            } else {
                error
            }
        })?;
    // A staged candidate first proves exact recoverability, storage and
    // configuration under the current lifecycle owner. Only the local
    // initialization boundary may proceed; ordinary ingress/effects stay held.
    #[cfg(unix)]
    let (update_gate, _update_control, _candidate_storage) = {
        let marker = crate::update_drain::local::quarantine(installation_paths.root())?;
        let quarantined = marker.is_some();
        let recovery = marker
            .as_ref()
            .and_then(crate::update_drain::local::recovery_reference)
            .cloned();
        if quarantined && stdio_mode {
            anyhow::bail!("rolling-update candidate is quarantined; stdio startup refused");
        }
        let gate = crate::update_drain::local::gate(installation_paths.root(), marker);
        let control = if stdio_mode {
            None
        } else {
            match crate::update_drain::local::Control::start(
                installation_paths.root(),
                Arc::clone(&gate),
            )
            .await
            {
                Ok(control) => Some(control),
                Err(error) if quarantined => return Err(error),
                Err(error) => {
                    tracing::warn!(error = %error, "rolling-update local control unavailable; update proof withheld");
                    None
                }
            }
        };
        if quarantined {
            // Exact, read-only local state precondition, under the existing
            // lifecycle owner. The proof retains bridge/browser ownership
            // through this early hold; it does not open application admission.
            let _recovery_proof = recovery.as_ref().and_then(|reference| {
                match crate::durable_state::verify_candidate_recovery(&_installation_lifecycle, reference).map(Arc::new) {
                    Ok(proof) if gate.record_candidate_recovery(&proof) => Some(proof),
                    _ => {
                        tracing::warn!("rolling candidate recovery precondition unverified; startup remains held");
                        None
                    }
                }
            });
            // Strict observation is tied to this exact checked recovery owner.
            // The handle stays alive even if the actual OS probe outlives its
            // bounded observation; no late success can qualify this candidate.
            let _storage = if let Some(proof) = _recovery_proof.as_ref() {
                let selected_stash = if registry.service("stash").is_some() {
                    crate::config::file_stash_root_path(config).map(Some)
                } else {
                    Ok(None)
                };
                match selected_stash.and_then(|stash| proof.start_storage(stash.as_deref())) {
                    Ok(mut storage) => {
                        if !storage.observe().await {
                            tracing::warn!(
                                "rolling candidate storage precondition unverified; startup remains held"
                            );
                        }
                        Some(storage)
                    }
                    Err(_) => {
                        tracing::warn!(
                            "rolling candidate selected storage unavailable; startup remains held"
                        );
                        None
                    }
                }
            } else {
                None
            };
            let local_startup = _recovery_proof.as_ref().is_some_and(|proof| {
                proof.storage_verified()
                    && proof.matches_startup_config(config).unwrap_or(false)
                    && candidate_local_startup_is_supported(
                        config,
                        transport,
                        integrated_trusted_host,
                        args.auto_update,
                        args.agent_messages,
                        &_installation_lifecycle,
                        proof,
                    )
                    .is_ok()
            });
            if !local_startup {
                tracing::warn!(
                    "rolling candidate local initialization unqualified; startup remains held"
                );
                wait_for_shutdown_signal("rolling_update_quarantine").await?;
                return Ok(ExitCode::SUCCESS);
            }
            (gate, control, _storage)
        } else {
            (gate, control, None)
        }
    };
    #[cfg(not(unix))]
    let update_gate = crate::update_drain::DrainGate::unsupported();
    #[cfg(unix)]
    let candidate_fenced = _candidate_storage.is_some();
    #[cfg(not(unix))]
    let candidate_fenced = false;
    crate::installation::bridge_lock::prepare(&installation_paths)
        .context("prepare local bridge durable-state ownership")?;
    let mut startup_effects =
        crate::update_drain::startup_effects::StartupEffects::new(Arc::clone(&update_gate));
    #[cfg(feature = "gateway")]
    crate::dispatch::agent_host::set_update_drain_gate(Arc::clone(&update_gate));
    // Local workers share one installation owner. This is still not a census
    // of every detached/background task, so the source stays unaccounted.
    let background_drain = Some(
        update_gate
            .runtime_source(crate::update_drain::DrainSource::BackgroundWorkers)
            .context("background update admission owner unavailable")?,
    );
    let mut background_workers =
        crate::update_drain::owned_worker::OwnedBackgroundWorkers::default();
    if let Some(source) = &background_drain {
        crate::dispatch::browser::runtime::bind_rolling_background(source.clone());
        crate::update_drain::owned_worker::bind_hosted_source(source.clone());
    }
    // Fresh qualification is decided before creating installation identity
    // or opening any runtime store, against the exact lifecycle-owned root.
    #[cfg(unix)]
    let fresh_generation =
        crate::update_drain::generation::fresh_installation(&installation_paths, config);
    // Preserve the existing refusal of a prepare with missing identity:
    // such a journal cannot perform recovery before existing identity check.
    let identity_missing =
        crate::installation::identity::existing_installation_id(&installation_paths).is_err();
    if identity_missing && !candidate_fenced {
        crate::dispatch::setup::access_bootstrap::reconcile_daemon_prepares(&installation_paths)
            .await
            .context("reconcile access-bootstrap prepare journal before identity creation")?;
    }
    let installation_id = crate::installation::identity::installation_id(&installation_paths)
        .with_context(|| {
            format!(
                "load durable Labby installation identity from {}",
                crate::installation::identity::installation_id_path(&installation_paths).display()
            )
        })?;
    #[cfg(unix)]
    if let Err(error) = update_gate.begin_generation(
        &_installation_lifecycle,
        &installation_id,
        fresh_generation,
        _update_control
            .as_ref()
            .and_then(crate::update_drain::local::Control::image_digest),
    ) {
        if !crate::update_drain::generation::definitely_unsettled(&installation_paths) {
            return Err(error.context("cannot invalidate prior rolling generation receipt"));
        }
        tracing::warn!(
            "rolling generation qualification unavailable; ordinary admission remains conservative"
        );
    }
    #[cfg(all(unix, feature = "gateway"))]
    if candidate_fenced
        && let Some(proof) = update_gate.candidate_idle_recovery()
        && !crate::dispatch::agent_host::qualify_candidate_idle(&installation_paths, &proof)
    {
        tracing::warn!("rolling candidate idle agent census unqualified; handoff remains withheld");
    }
    if !crate::dispatch::browser::runtime::rolling_unused(&installation_paths)
        && let Some(source) = &background_drain
    {
        source.mark_unknown();
    }
    remove_abandoned_temporary_files(installation_paths.root());
    if !identity_missing && !candidate_fenced {
        crate::dispatch::setup::access_bootstrap::reconcile_daemon_prepares(&installation_paths)
            .await
            .context("reconcile access-bootstrap prepare journal before serving")?;
    }
    // A candidate preflight requires all prepares terminal; never activate,
    // revoke or delete prepared outputs during fenced startup.
    let capability_health = crate::runtime_health::SubsystemHealth::process();
    let mut state_directories = vec![installation_paths.root().to_path_buf()];
    if registry.service("stash").is_some() {
        state_directories.extend(crate::config::file_stash_root_path(config).ok());
    }
    let storage_watch = crate::storage_health::StorageWatchOwner::new();
    startup_effects.start_or_hold(storage_watch.launcher(
        state_directories,
        Arc::clone(&capability_health),
        background_drain.clone(),
    ));
    for problem in crate::composition::config_check::runtime_guard_problems(config, Some(&host)) {
        if !problem.fatal {
            capability_health.record_degraded(problem.code, problem.message.clone());
            tracing::warn!(
                subsystem = "startup",
                phase = "capability.guard",
                code = problem.code,
                detail = %problem.message,
                "configuration guard is degrading a Labby capability"
            );
        }
    }

    let access_runtime = match access_db_path() {
        Ok(path) => {
            let runtime = Arc::new(AccessRuntime::initialize(path).await);
            if let crate::access::AccessRuntimeStatus::Blocked(reason) = runtime.status().await {
                capability_health.record_degraded(
                    crate::runtime_health::ACCESS_UNAVAILABLE,
                    format!("access runtime is blocked: {reason:?}"),
                );
            }
            runtime
        }
        Err(error) => {
            // Access enforcement is not active yet, so preserve existing serve
            // availability while exposing a typed blocked runtime to every
            // transport. Do not log ambient path/config details.
            capability_health.record_degraded(
                crate::runtime_health::ACCESS_UNAVAILABLE,
                format!("access state path could not be resolved: {error}"),
            );
            tracing::warn!("access runtime unavailable: state path could not be resolved");
            Arc::new(AccessRuntime::blocked_unavailable())
        }
    };
    // Hermetic live-test binaries need a durable principal behind the static bearer so the
    // protected API/MCP/CLI adapters exercise their real authority paths. This hook is compiled
    // out of product builds and only active in test-support (`proxy-testkit`) builds, where it
    // still requires the explicit `LABBY_E2E_BOOTSTRAP_STATIC_OWNER=1` opt-in; production owner
    // bootstrap continues to require an authenticated browser session.
    if cfg!(feature = "proxy-testkit")
        && std::env::var_os("LABBY_E2E_BOOTSTRAP_STATIC_OWNER").as_deref()
            == Some(std::ffi::OsStr::new("1"))
    {
        let identity = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "static-bearer:primary",
        )
        .context("construct live-test static bearer identity")?;
        access_runtime
            .bootstrap_owner(
                crate::access::BootstrapOwnerInput::new(identity, "Local", "Default")
                    .context("construct live-test owner bootstrap")?,
            )
            .await
            .context("bootstrap live-test static bearer authority")?;
    }
    let stash_selected = registry.service("stash").is_some();
    let defer_stash_janitor = !startup_effects.can_start_eagerly();
    let file_stash_runtime = initialize_selected_file_stash_runtime(
        &registry,
        config,
        capability_health.as_ref(),
        defer_stash_janitor,
        background_drain.clone(),
    )
    .await;
    if defer_stash_janitor && stash_selected {
        let runtime = Arc::clone(&file_stash_runtime);
        startup_effects.start_or_hold(move || runtime.start_janitor());
    }

    let suppress_upstream_runtime = stdio_recursion_guard_active(stdio_mode, spawn_depth);
    #[cfg(feature = "gateway")]
    let recursion_guard_degrades_upstreams =
        stdio_guard_degrades_gateway(config, suppress_upstream_runtime);
    #[cfg(not(feature = "gateway"))]
    let recursion_guard_degrades_upstreams = false;
    if recursion_guard_degrades_upstreams {
        capability_health.record_degraded(
            crate::runtime_health::STDIO_UPSTREAM_RUNTIME_SUPPRESSED,
            format!(
                "configured/discovered upstream MCP runtime is unavailable in this nested stdio process because LABBY_SPAWN_DEPTH={}; no live Labby daemon bridge was detected, so start or recover the canonical daemon, or launch a top-level Labby process without LABBY_SPAWN_DEPTH",
                spawn_depth.unwrap_or_default()
            ),
        );
    }
    let mut bearer_token = http_token();
    let auth_config =
        resolve_auth_for_config(&config).context("invalid HTTP auth configuration")?;
    let resource_registry = matches!(auth_config.mode, AuthMode::OAuth)
        .then(labby_auth::resource_registry::ResourceRegistry::new);
    // The files extension keeps its sealing key in the installation root, so
    // pending uploads and relay tickets survive a restart. The auth key may be
    // in a directory Labby cannot write.
    #[cfg(feature = "gateway")]
    crate::mcp::files_extension::configure(
        config.mcp.files.as_ref(),
        Some(installation_paths.root()),
    );
    // SECURITY: Only log metadata — never resolved secret values.
    // Safe fields: enum names, booleans, counts. Forbidden: URL strings, token values, key material.
    tracing::info!(
        subsystem = "api_server",
        phase = "auth.config",
        auth_mode = ?auth_config.mode,
        public_url_configured = auth_config.public_url.is_some(),
        bearer_token_configured = bearer_token.is_some(),
        "http auth configuration resolved"
    );
    // An installation that resolved a different root starts an empty
    // authorization store. Name both paths once at startup; never migrate.
    if let Some(legacy) = crate::config::legacy_auth_store(&auth_config) {
        tracing::warn!(
            subsystem = "api_server",
            phase = "auth.config",
            "{}",
            legacy.message()
        );
    }
    let notifier = PeerNotifier::default();
    notifier.peers.set_catalog_drain(background_drain.clone());
    // WIRING (SEC): tighten loose ~/.labby/.env permissions at every startup so a
    // freshly-created file (which may be 0644) is corrected to 0600 before any
    // secrets are read.  heal_env_file_permissions is idempotent and a no-op on
    // non-Unix targets.  Do NOT call this after secrets are already in memory —
    // only the on-disk file mode matters here.
    if let Ok(env_path) = dotenv_path() {
        heal_env_file_permissions(&env_path);
    }

    #[cfg(feature = "skills")]
    let skill_library_runtime =
        bootstrap_selected_skill_library_with(&registry, capability_health.as_ref(), || {
            bootstrap_skill_library(config)
        });
    #[cfg(feature = "skills")]
    let skills_selected =
        registry.service("skills").is_some() || registry.service("skill_sources").is_some();
    #[cfg(feature = "skills")]
    if skill_library_runtime.is_none() && skills_selected {
        // Skills can be enabled without Artifact services. Scan the configured
        // directory before accepting requests in that configuration too.
        crate::skills::registry::first_party_generation_manager();
    }
    #[cfg(feature = "skills")]
    if let Some(runtime) = skill_library_runtime.as_ref() {
        let access = Arc::clone(&access_runtime);
        let runtime = Arc::clone(runtime);
        let follow_drain = background_drain.clone();
        background_workers.launch(&mut startup_effects, move |cancel| {
            crate::dispatch::skill_library::follow_reconciler::run_owned(
                cancel,
                access,
                runtime,
                follow_drain,
            )
        });
    }
    #[cfg(feature = "skills")]
    if skill_library_runtime.is_some() || skills_selected {
        // Skills saved, edited, or removed under `$LABBY_HOME/skills` go live
        // without a restart. Their manifests are listed as resources, so
        // subscribed clients get `resources/list_changed`.
        let peers = notifier.peers.clone();
        let notify_skills = Arc::new(move || {
            crate::mcp::catalog_coalesce::schedule_catalog_notification(
                &peers,
                crate::mcp::catalog_notifications::CatalogNotificationChanges::skills_resources(),
                labby_runtime::catalog_notify::SOURCE_SKILLS_DIRECTORY,
            );
        });
        // Skills from `[[skills.sources]]` git repositories: serve the cached
        // checkouts now, then fetch on each source's interval.
        let on_source_change = Arc::clone(&notify_skills);
        crate::skills::git_sources::configured_idle(&config.skills, background_drain.as_ref());
        let git_drain = background_drain.clone();
        if startup_effects.can_start_eagerly() {
            // Ordinary startup preserves prune, cache publication and sync order.
            crate::skills::git_sources::spawn(
                &config.skills,
                move || on_source_change(),
                git_drain,
            );
        } else {
            // Cached local publication precedes readiness. Cache pruning and
            // remote sync remain held until release, and a rejected local
            // generation cannot qualify candidate startup.
            let (outcome, launch) = crate::skills::git_sources::prepare_cached_sources(
                &config.skills,
                move || on_source_change(),
                git_drain,
            );
            if matches!(
                outcome,
                Some(crate::skills::registry::LocalRescanOutcome::Rejected(_))
            ) {
                anyhow::bail!("rolling candidate cached skill publication refused");
            }
            startup_effects.start_or_hold(launch);
        }
        let watch_drain = background_drain.clone();
        background_workers.launch(&mut startup_effects, move |cancel| {
            crate::skills::watch::run_owned(move || notify_skills(), watch_drain, cancel)
        });
    }
    config
        .artifact_private_hosts()
        .map_err(anyhow::Error::msg)?;
    #[cfg(feature = "gateway")]
    let gateway_manager = build_gateway_runtime(
        config,
        capability_health.as_ref(),
        &auth_config,
        transport,
        spawn_depth,
        suppress_upstream_runtime,
        registry.clone(),
        notifier.clone(),
        resource_registry.clone(),
        integrated_trusted_host,
        oauth_theme,
        Arc::clone(&update_gate),
        background_drain.clone(),
        &mut startup_effects,
        &mut background_workers,
    )
    .await?;
    #[cfg(feature = "gateway")]
    let bootstrap_policy = Arc::new(
        crate::dispatch::access_bootstrap::GatewayBootstrapPolicyAuthority::new(
            gateway_manager.as_ref().clone(),
            access_runtime.as_ref().clone(),
        ),
    );
    #[cfg(feature = "gateway")]
    let access_credential_adapter = access_runtime.credential_adapter(bootstrap_policy.clone());
    #[cfg(feature = "gateway")]
    let access_bootstrap_proof = Arc::new(
        crate::dispatch::access_bootstrap::DaemonAccessBootstrapProofService::new(
            access_runtime.as_ref().clone(),
            bootstrap_policy,
        ),
    );
    #[cfg(not(feature = "gateway"))]
    reject_protected_routes_without_gateway(config, capability_health.as_ref())?;
    // Only now has everything that can refuse this config accepted it. Saving it
    // earlier would let a failed start replace the copy that rescues the next.
    remember_last_good_config(&config_path);
    if stdio_mode {
        tracing::info!(
            subsystem = "api_server",
            phase = "disabled",
            "api server disabled for stdio transport"
        );
        tracing::info!(
            subsystem = "web_server",
            phase = "disabled",
            "web server disabled for stdio transport"
        );
        #[cfg(feature = "gateway")]
        {
            let result = run_stdio(
                Arc::new(registry),
                Arc::clone(&gateway_manager),
                Arc::clone(&access_runtime),
                Arc::clone(&file_stash_runtime),
                Some(Arc::from(installation_id.as_str())),
                notifier,
                spawn_depth,
                suppress_upstream_runtime,
                recursion_guard_degrades_upstreams,
                args.no_bundled_skills,
                StdioAgentOptions {
                    claude_channel: args.claude_channel,
                    messages: args.agent_messages,
                },
            )
            .await;
            if !background_workers.shutdown(Duration::from_secs(5)).await {
                tracing::warn!("hosted background worker settlement unconfirmed");
            }
            finish_storage_watch(&storage_watch).await;
            return result;
        }
        #[cfg(not(feature = "gateway"))]
        {
            let result = run_stdio(
                Arc::new(registry),
                Arc::clone(&access_runtime),
                Arc::clone(&file_stash_runtime),
                Some(Arc::from(installation_id.as_str())),
                notifier,
                spawn_depth,
                suppress_upstream_runtime,
                recursion_guard_degrades_upstreams,
                args.no_bundled_skills,
            )
            .await;
            if !background_workers.shutdown(Duration::from_secs(5)).await {
                tracing::warn!("hosted background worker settlement unconfirmed");
            }
            finish_storage_watch(&storage_watch).await;
            return result;
        }
    }

    if matches!(transport, Transport::Http) && host.is_empty() {
        anyhow::bail!("HTTP host cannot be empty — set LABBY_MCP_HTTP_HOST or mcp.host in config");
    }

    #[cfg(feature = "gateway")]
    crate::mcp::server::verify_upstream_subject_resolution_support()
        .context("verify upstream OAuth subject-resolution wiring")?;

    // First-run self-bootstrap: when no MCP token is configured, OAuth is not
    // active, AND the bind is loopback, save a generated token in ~/.labby/.env
    // so the local server starts authenticated, also when that file already
    // exists without one. Guided configuration belongs to `labby setup`.
    //
    // Loopback gate (HIGH-1): we deliberately do NOT auto-bootstrap on a
    // non-loopback bind. An explicit `--host 0.0.0.0` with no auth must still
    // hit the lab-319g safety gate below and bail — silently minting a token
    // would turn a misconfiguration into a publicly reachable server.
    //
    // The saved token is authoritative in-process immediately
    // (`bearer_token = Some(token)`), so the running server always
    // authenticates with the token in that file even if exporting it fails.
    // We THEN export a generated one via dotenvy so downstream
    // LABBY_MCP_HTTP_TOKEN readers also see it. dotenvy owns its own set_var,
    // keeping this crate unsafe-free (the workspace forbids unsafe_code). A
    // token that cannot be saved stops startup: the server would otherwise run
    // without authentication.
    if !peer_auth_enabled
        && crate::dispatch::setup::should_bootstrap(
            bearer_token.is_some(),
            matches!(auth_config.mode, AuthMode::OAuth),
        )
        && (is_loopback_host(&host) || matches!(transport, Transport::UnixSocket))
    {
        let own = crate::dispatch::setup::saved_token::ServerAddress {
            host: Some(host.clone()),
            port: matches!(transport, Transport::Http).then_some(port),
            public_url: auth_config.public_url.as_ref().map(ToString::to_string),
        };
        match crate::dispatch::setup::bootstrap(&own).context(
            "refusing to start without authentication: no bearer token could be saved; \
                 set LABBY_MCP_HTTP_TOKEN in this server's environment or repair the file",
        )? {
            crate::dispatch::setup::BootstrapOutcome::Created { env_path, token } => {
                if let Err(error) = dotenvy::from_read_override(
                    format!("LABBY_MCP_HTTP_TOKEN={token}\n").as_bytes(),
                ) {
                    // The parser's own message quotes the line, token included.
                    let error = labby_runtime::dotenv::describe_error(&error, None);
                    capability_health.record_degraded(
                        crate::runtime_health::BOOTSTRAP_ENV_RELOAD_DEGRADED,
                        format!("generated bearer token could not be exported: {error}"),
                    );
                    tracing::error!(
                        surface = "cli",
                        service = "serve",
                        error = %error,
                        "failed to export the generated token into the process env; \
                         in-process token is authoritative, downstream env readers may not see it"
                    );
                }
                bearer_token = Some(token);
                tracing::info!(
                    surface = "cli",
                    service = "serve",
                    "first run: generated LABBY_MCP_HTTP_TOKEN and wrote ~/.labby/.env"
                );
                // Do NOT print the token itself — stderr is commonly captured
                // by systemd/journald/Docker, which would persist the secret
                // (the project forbids logging secrets). The token is in the
                // 0600 .env; point the operator there instead.
                eprintln!("\n  Lab first-run setup");
                eprintln!(
                    "  Generated an MCP bearer token in {} (mode 0600).",
                    env_path.display()
                );
                eprintln!("  For guided configuration, stop this server and run `labby setup`.");
                if matches!(transport, Transport::Http) {
                    eprintln!("  The operator UI is available at the configured HTTP / endpoint.");
                }
                eprintln!(
                    "  For remote clients, read the token from that file (e.g. `grep LABBY_MCP_HTTP_TOKEN {}`).\n",
                    env_path.display()
                );
            }
            // An empty LABBY_MCP_HTTP_TOKEN in the environment hid this token.
            crate::dispatch::setup::BootstrapOutcome::AlreadyPresent { env_path, token } => {
                bearer_token = Some(token);
                tracing::info!(
                    surface = "cli",
                    service = "serve",
                    env_path = %env_path.display(),
                    "using the saved LABBY_MCP_HTTP_TOKEN; the environment has none"
                );
            }
            crate::dispatch::setup::BootstrapOutcome::Declined { reason } => {
                anyhow::bail!(
                    "refusing to start without authentication: {reason}. \
                     Alternatively, set LABBY_MCP_HTTP_TOKEN in this server's environment"
                );
            }
        }
    }

    let credential_auth_configured =
        bearer_token.is_some() || matches!(auth_config.mode, AuthMode::OAuth);
    if integrated_trusted_host && credential_auth_configured {
        anyhow::bail!(
            "integrated trusted-host mode cannot combine Labby bearer or OAuth identity paths"
        );
    }
    if peer_auth_enabled && credential_auth_configured {
        anyhow::bail!(
            "Unix peer-credential authorization cannot be combined with bearer or OAuth authentication"
        );
    }
    let auth_configured = credential_auth_configured || peer_auth_enabled;

    // Safety gate: refuse to bind on a non-localhost HTTP address without
    // any auth configured (lab-319g). This prevents accidental
    // unauthenticated deployment on a LAN-accessible address.
    if matches!(transport, Transport::Http) && !auth_configured && !is_loopback_host(&host) {
        anyhow::bail!(
            "refusing to bind HTTP on {host}:{port} without authentication. \
             Set LABBY_MCP_HTTP_TOKEN or LABBY_AUTH_MODE=oauth, or bind to \
             127.0.0.1 for local-only access."
        );
    }
    if matches!(transport, Transport::UnixSocket) && !auth_configured {
        anyhow::bail!(
            "refusing to bind a Unix socket without authentication; configure a bearer token, OAuth, or mcp.peer_uid/mcp.peer_gid"
        );
    }

    let oauth_state = if matches!(auth_config.mode, AuthMode::OAuth) {
        let resources = resource_registry
            .clone()
            .expect("OAuth mode initializes a resource registry");
        let state = if candidate_fenced {
            labby_auth::state::AuthState::new_candidate_with_resource_registry_and_cleanup_drain(
                auth_config.clone(),
                resources,
                background_drain.clone(),
            )
            .await
        } else {
            labby_auth::state::AuthState::new_with_resource_registry_and_cleanup_drain(
                auth_config.clone(),
                resources,
                background_drain.clone(),
            )
            .await
        }
        .with_context(|| {
            format!(
                "initialize labby-auth OAuth state with the auth store {}",
                auth_config.sqlite_path.display()
            )
        })?;
        if candidate_fenced {
            let cleanup_state = state.clone();
            startup_effects.start_or_hold(move || cleanup_state.start_deferred_cleanup());
        }
        Some(state)
    } else {
        None
    };
    #[cfg(feature = "gateway")]
    if bearer_token.is_none() && oauth_state.is_none() {
        if args.mcp_events {
            anyhow::bail!(
                "--mcp-events requires authenticated HTTP MCP (configure bearer or OAuth authentication)"
            );
        }
        if args.agent_messages {
            anyhow::bail!(
                "--agent-messages requires authenticated TCP MCP (configure bearer or OAuth authentication)"
            );
        }
    }
    let project_session_state = if let Some(oauth_state) = oauth_state.as_ref() {
        Some(
            labby_auth::project_session::ProjectSessionState::from_store(
                oauth_state.store.clone(),
                "__Host-labby-session",
            )
            .expect("the fixed project session cookie name has a __Host- prefix"),
        )
    } else {
        // Without OAuth this store only holds project browser sessions, so the
        // gateway serves its other clients without it.
        match labby_auth::project_session::ProjectSessionState::open(
            auth_config.sqlite_path.clone(),
            "__Host-labby-session",
        )
        .await
        {
            Ok(sessions) => Some(sessions),
            Err(error) => {
                let detail = format!(
                    "project browser sessions are off because the auth store {} cannot be used: {error}",
                    auth_config.sqlite_path.display()
                );
                tracing::error!(
                    subsystem = "startup",
                    phase = "project_sessions.unavailable",
                    kind = error.kind(),
                    "{detail}"
                );
                capability_health
                    .record_degraded(crate::runtime_health::BROWSER_SESSIONS_UNAVAILABLE, detail);
                None
            }
        }
    };

    let web_assets_dir = resolve_web_assets_dir(&config.web);
    let embedded_web_assets_enabled =
        web_assets_dir.is_none() && crate::api::web::embedded_web_assets_available();

    let oauth_enabled = matches!(auth_config.mode, AuthMode::OAuth);
    let notification_center = match crate::notifications::NotificationCenter::open().await {
        Ok(center) => Arc::new(center),
        Err(error) => {
            tracing::warn!(
                subsystem = "notifications",
                error = %error,
                "stored notification inbox unavailable; GET /v1/notifications answers service_unavailable"
            );
            Arc::new(crate::notifications::NotificationCenter::unreadable())
        }
    };

    let mut state = AppState::from_registry(registry)
        .with_config(config.clone())
        .with_notification_center(notification_center)
        .with_access_runtime(Arc::clone(&access_runtime))
        .with_file_stash_runtime(Arc::clone(&file_stash_runtime))
        .with_http_bind_host(host.clone());
    #[cfg(feature = "gateway")]
    {
        state.agent_notifications =
            match crate::dispatch::codemode_notices::NoticeStore::open_installation().await {
                Ok(store) => store,
                Err(error) => {
                    tracing::error!(
                        subsystem = "agent_notifications",
                        kind = error.kind(),
                        "durable agent inbox unavailable; notification operations disabled, no memory fallback"
                    );
                    capability_health.record_degraded(
                        crate::runtime_health::AGENT_NOTIFICATIONS_UNAVAILABLE,
                        format!(
                            "agent notifications are off because the durable inbox {} cannot be opened: {}",
                            crate::dispatch::codemode_notices::inbox_path(installation_paths.root())
                                .display(),
                            error.kind()
                        ),
                    );
                    crate::dispatch::codemode_notices::NoticeStore::disabled()
                }
            };
    }
    // MCP Events poll and push streams are on for every authenticated HTTP
    // daemon; `--mcp-events` adds webhook subscriptions, the only mode that
    // makes Labby call out to a caller-chosen URL.
    #[cfg(feature = "gateway")]
    if args.mcp_events
        || (matches!(transport, Transport::Http)
            && (bearer_token.is_some() || oauth_state.is_some())
            && state.agent_notifications.is_enabled())
    {
        match crate::dispatch::agent_events::AgentEvents::open(
            state.agent_notifications.clone(),
            args.mcp_events,
        )
        .await
        {
            Ok(events) => state.agent_events = Some(Arc::new(events)),
            Err(error) if args.mcp_events => {
                return Err(anyhow::Error::new(error).context("open durable MCP Events delivery"));
            }
            Err(error) => tracing::warn!(
                subsystem = "agent_events",
                error = %error,
                "MCP Events unavailable; events/* answers method not found"
            ),
        }
    }
    #[cfg(feature = "gateway")]
    if args.agent_messages {
        if !state.agent_notifications.is_enabled() {
            anyhow::bail!("--agent-messages requires the durable notification inbox");
        }
        let key =
            crate::dispatch::agent_messages::proof::MessageKey::open_at(installation_paths.root())
                .context("open private message installation key")?;
        let installation = crate::dispatch::codemode_notices::inbox_binding(
            installation_paths.root(),
            &installation_id,
        );
        state.agent_messages = Some(Arc::new(
            crate::dispatch::agent_messages::http::HttpMessageRuntime::new(key, installation),
        ));
    }
    state.installation_id = Some(Arc::from(installation_id));
    #[cfg(feature = "gateway")]
    {
        state = state
            .with_access_credential_adapter(access_credential_adapter)
            .with_access_bootstrap_proof(access_bootstrap_proof);
    }
    if let Some(project_session_state) = project_session_state {
        state = state.with_project_session_state(project_session_state);
    }
    #[cfg(feature = "skills")]
    if let Some(skill_library_runtime) = skill_library_runtime {
        state = state
            .with_skill_library(Arc::clone(&skill_library_runtime.service))
            .with_skill_library_imports(Arc::clone(&skill_library_runtime.imports));
    }
    let public_relay_store = crate::oauth::public_relay::PublicRelayRegistryStore::new(
        crate::oauth::public_relay::PublicRelayRegistryStore::default_path(),
    );
    let public_relay_registry_path = public_relay_store.path().to_path_buf();
    // The public relay is an optional feature. Only attempt to load — and
    // only warn on failure — when the sidecar registry file actually
    // exists; an absent file is the expected "not configured" state, not an
    // error, and shouldn't spam startup logs on every unconfigured install.
    // Matches the same `path().exists()` gate already used in
    // `cli/doctor.rs::load_optional_public_relay_manager`.
    if public_relay_store.path().exists() {
        match crate::oauth::public_relay::PublicRelayRegistryManager::load(public_relay_store).await
        {
            Ok(manager) => {
                tracing::info!(
                    subsystem = "startup",
                    phase = "oauth.public_relay.loaded",
                    registry_path = %manager.store().path().display(),
                    machine_count = manager.count().await,
                    "public oauth callback relay registry loaded"
                );
                let manager = Arc::new(manager);
                crate::oauth::public_relay::install_public_relay_manager(Arc::clone(&manager));
                state = state.with_public_relay_manager(manager);
            }
            Err(error) => {
                crate::oauth::public_relay::set_public_relay_manager(None);
                capability_health.record_degraded(
                    crate::runtime_health::OAUTH_RELAY_UNAVAILABLE,
                    format!("configured public OAuth callback relay failed to load: {error}"),
                );
                tracing::warn!(
                    subsystem = "startup",
                    phase = "oauth.public_relay.disabled",
                    registry_path = %public_relay_registry_path.display(),
                    kind = error.kind(),
                    error = %error,
                    "public oauth callback relay disabled because registry failed to load"
                );
            }
        }
    } else {
        crate::oauth::public_relay::set_public_relay_manager(None);
    }
    if credential_auth_configured {
        let deriver = if candidate_fenced {
            crate::observability::activity::ActorKeyDeriver::load_existing()
        } else {
            crate::observability::activity::ActorKeyDeriver::load_or_create()
        };
        match deriver {
            Ok(deriver) => {
                state = state.with_actor_key_deriver(deriver);
            }
            Err(error) => {
                let detail = crate::runtime_health::error_chain(error.as_ref());
                capability_health.record_degraded(
                    crate::runtime_health::ACTOR_KEY_UNAVAILABLE,
                    format!("actor-key derivation is disabled: {detail}"),
                );
                tracing::warn!(
                    error = %detail,
                    "actor_key derivation disabled because actor-key secret could not be loaded"
                );
            }
        }
    }
    #[cfg(feature = "gateway")]
    {
        // A Linear sign-in renews by asking Linear again through the grant the
        // gateway keeps for that user.
        if let Some(oauth_state) = oauth_state.as_ref() {
            let grants = Arc::clone(&gateway_manager);
            oauth_state.set_upstream_oauth_managers(Arc::new(move |upstream, subject| {
                let grants = Arc::clone(&grants);
                Box::pin(async move {
                    grants
                        .upstream_oauth_manager_for_subject(&upstream, &subject)
                        .await
                        .map_err(|error| labby_auth::error::AuthError::Server(error.to_string()))
                })
            }));
        }
        state = state.with_gateway_manager(Arc::clone(&gateway_manager));
    }
    state = state.with_auth_config(auth_config);
    if let Some(verifier) = trusted_host_verifier {
        state = state.with_trusted_host_verifier(verifier);
    }
    let web_ui_auth_disabled = if peer_auth_enabled || integrated_trusted_host {
        false
    } else {
        resolve_web_ui_auth_disabled(
            &config.web,
            web_assets_dir.is_some() || embedded_web_assets_enabled,
            oauth_enabled,
        )?
    };
    state = state.with_web_ui_auth_disabled(web_ui_auth_disabled);

    // lab-bg3e.3 Q5 reframe: prominent startup banner whenever the web UI
    // is reachable without authentication. v1 ships unsecured by design;
    // operators must understand any local process can write ~/.labby/.env.
    if web_ui_auth_disabled {
        let banner = "==================================================================\n\
                      ⚠  Lab web UI is running WITHOUT authentication.\n\
                      ⚠  Any local process can read or modify your configuration.\n\
                      ⚠  Set up OAuth (LABBY_AUTH_MODE=oauth) to secure the API.\n\
                      ==================================================================";
        eprintln!("\n{}\n", stderr_theme().warn(banner));
        tracing::warn!(
            subsystem = "web_server",
            phase = "startup.banner",
            "lab web UI started without authentication; any local process can write ~/.labby/.env"
        );
    }

    if let Some(web_assets_dir) = web_assets_dir {
        tracing::info!(
            subsystem = "web_server",
            phase = "assets.enabled",
            path = %web_assets_dir.display(),
            source = "filesystem",
            cache_policy = "index:no-store, assets:public max-age=31536000 immutable",
            "web assets detected"
        );
        state = state.with_web_assets_dir(web_assets_dir);
    } else if embedded_web_assets_enabled {
        tracing::info!(
            subsystem = "web_server",
            phase = "assets.enabled",
            source = "embedded",
            cache_policy = "index:no-store, assets:public max-age=31536000 immutable",
            "embedded Labby web assets detected"
        );
        state = state.with_embedded_web_assets();
    } else {
        tracing::info!(
            subsystem = "web_server",
            phase = "assets.disabled",
            "no web assets directory found"
        );
    }
    tracing::info!(
        subsystem = "startup",
        phase = "bootstrap.plan",
        api_server_enabled = true,
        web_server_enabled = state.web_assets_enabled(),
        mcp_server_enabled = matches!(transport, Transport::Http | Transport::UnixSocket),
        gateway_client_enabled = cfg!(feature = "gateway") && !config.upstream.is_empty(),
        oauth_upstream_enabled = config
            .upstream
            .iter()
            .any(|upstream| upstream.oauth.is_some()),
        web_ui_auth_disabled = state.web_ui_auth_disabled,
        "startup plan resolved"
    );

    #[cfg(feature = "gateway")]
    let upstream_shutdown = Arc::clone(&gateway_manager);
    let background_shutdown = background_drain.clone();
    let catalog_shutdown = notifier.peers.clone();
    let auth_cleanup = oauth_state.clone();
    let result = run_http(
        &host,
        port,
        bearer_token,
        state,
        oauth_state,
        &config.mcp,
        &config.api.cors_origins,
        notifier,
        matches!(transport, Transport::Http | Transport::UnixSocket),
        transport,
        unix_listener_config,
        peer_auth_enabled,
        args.auto_update,
        args.stage_updates,
        Arc::clone(&update_gate),
        background_drain,
        startup_effects,
    )
    .await;
    if !background_workers.shutdown(Duration::from_secs(5)).await {
        tracing::warn!("hosted background worker settlement unconfirmed");
        if let Some(source) = &background_shutdown {
            source.mark_unknown();
        }
    }
    if let Some(auth) = auth_cleanup
        && !auth.shutdown_cleanup().await
    {
        tracing::warn!("auth record cleanup settlement not confirmed");
        if let Some(source) = &background_shutdown {
            source.mark_unknown();
        }
    }
    if !finish_storage_watch(&storage_watch).await
        && let Some(source) = &background_shutdown
    {
        source.mark_unknown();
    }
    let stash_settled = file_stash_runtime.shutdown().await;
    if stash_selected
        && !stash_settled
        && let Some(source) = &background_shutdown
    {
        source.mark_unknown();
    }
    if !catalog_shutdown
        .shutdown_catalog_flush(Duration::from_secs(5))
        .await
        && let Some(source) = &background_shutdown
    {
        source.mark_unknown();
    }
    if !crate::dispatch::browser::runtime::rolling_unused(&installation_paths)
        && let Some(source) = &background_shutdown
    {
        source.mark_unknown();
    }
    // Last, so that nothing still stopping can reconnect an upstream.
    #[cfg(feature = "gateway")]
    upstream_shutdown.shutdown_upstream_pool().await;
    #[cfg(unix)]
    if result.is_ok() {
        // A terminal generation receipt requires every owning source's
        // explicit shutdown settlement. An ordinary successful listener exit
        // alone is never evidence that detached work stopped.
        if update_gate.finish_generation() {
            tracing::info!("rolling generation settlement receipt recorded");
        }
    }
    result
}

#[cfg(unix)]
fn candidate_local_startup_is_supported(
    config: &LabConfig,
    transport: Transport,
    integrated_trusted_host: bool,
    auto_update: bool,
    agent_messages: bool,
    lifecycle: &crate::installation::InstallationLifecycleLock,
    proof: &crate::durable_state::CandidateRecoveryProof,
) -> Result<()> {
    #[cfg(all(target_os = "linux", feature = "gateway"))]
    {
        require_local_gateway_startup(
            config,
            transport,
            false,
            integrated_trusted_host,
            std::env::var_os("LABBY_MCP_PROXY_AGGREGATE").as_deref()
                == Some(std::ffi::OsStr::new("1")),
        )?;
        anyhow::ensure!(!auto_update, "candidate updater effects unsupported");
        let auth = resolve_auth_for_config(config)?;
        anyhow::ensure!(
            proof.covers_existing_file(&auth.sqlite_path)
                && proof.covers_existing_file(&lifecycle.paths().access_db()),
            "candidate identity stores not covered by authenticated recovery"
        );
        match auth.mode {
            AuthMode::Bearer => anyhow::ensure!(
                http_token().is_some(),
                "existing candidate bearer identity unavailable"
            ),
            AuthMode::OAuth => {
                anyhow::ensure!(
                    proof.covers_existing_file(&auth.key_path),
                    "candidate signing identity not covered by authenticated recovery"
                );
                anyhow::ensure!(
                    auth.resolved_inbound_provider()?
                        != labby_auth::config::InboundProviderKind::Authelia,
                    "candidate OAuth provider requires remote discovery"
                );
            }
        }
        crate::config::validate_for_serve(config)?;
        crate::dispatch::setup::access_bootstrap::check_candidate_prepare_journals(lifecycle)?;
        crate::observability::activity::ActorKeyDeriver::load_existing()?;
        if agent_messages {
            anyhow::ensure!(
                proof.covers_existing_file(
                    &lifecycle
                        .paths()
                        .root()
                        .join("agent-notifications/messaging.key")
                ),
                "existing messaging identity unavailable"
            );
        }
        Ok(())
    }
    #[cfg(not(all(target_os = "linux", feature = "gateway")))]
    {
        let _ = (
            config,
            transport,
            integrated_trusted_host,
            auto_update,
            agent_messages,
            lifecycle,
            proof,
        );
        anyhow::bail!("candidate local startup unsupported")
    }
}

async fn finish_storage_watch(owner: &crate::storage_health::StorageWatchOwner) -> bool {
    let settled = owner.shutdown(Duration::from_secs(5)).await;
    if !settled {
        tracing::warn!(
            subsystem = "storage",
            "storage watcher settlement not confirmed"
        );
    }
    settled
}

fn resolve_web_assets_dir(web: &crate::config::WebPreferences) -> Option<PathBuf> {
    let from_env = std::env::var("LABBY_WEB_ASSETS_DIR")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from);
    let from_config = web.assets_dir.clone();

    [from_env, from_config]
        .into_iter()
        .flatten()
        .find(|path| path.join("index.html").is_file())
}

fn resolve_web_ui_auth_disabled(
    web: &crate::config::WebPreferences,
    web_assets_enabled: bool,
    oauth_enabled: bool,
) -> Result<bool> {
    if let Some(setting) = crate::config::resolve_web_ui_auth_disabled_env()? {
        if setting.legacy_alias {
            tracing::warn!(
                env_var = setting.source,
                canonical_env_var = crate::config::WEB_UI_AUTH_DISABLED_ENV,
                "legacy web UI auth-disable env var used; prefer canonical env var"
            );
        }
        return Ok(setting.disabled);
    }

    if let Some(disabled) = web.disable_auth {
        return Ok(disabled);
    }

    // Authentication is enabled by default whenever the hosted UI is served.
    // Bearer-only installs now exchange the static operator credential for a
    // short-lived HttpOnly browser session, so there is no reason to render a
    // synthetic authenticated shell merely because OAuth is absent. Explicit
    // dev/test overrides above remain available when an operator truly wants
    // the bypass.
    let _ = (web_assets_enabled, oauth_enabled);
    Ok(false)
}

/// Name the Labby-owned app surfaces whose `config.toml` section is absent
/// and which therefore run at their on-by-default posture. One INFO line at
/// startup, only when something is inherited, so an operator can see which
/// surface defaults were applied. A missing file inherits everything; an
/// unreadable one is the loader's error to report.
fn log_inherited_app_surface_defaults(config_path: &Path, config: &LabConfig) {
    let raw = match std::fs::read_to_string(config_path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return,
    };
    let inherited = crate::config::inherited_app_surface_sections(&raw);
    if inherited.is_empty() {
        return;
    }
    tracing::info!(
        subsystem = "startup",
        phase = "bootstrap.app_surface_defaults",
        inherited_sections = ?inherited,
        code_mode_enabled = config.code_mode.enabled,
        code_mode_ui_enabled = config.code_mode.mcp_ui_enabled,
        mcp_apps_manager = config.mcp_apps.manager,
        mcp_apps_skill_library = config.mcp_apps.skill_library,
        mcp_apps_add_server = config.mcp_apps.add_server,
        mcp_apps_server_logs = config.mcp_apps.server_logs,
        mcp_apps_gateway_status = config.mcp_apps.gateway_status,
        mcp_apps_settings = config.mcp_apps.settings,
        "config.toml inherits app surface defaults: text Code Mode stays enabled, \
         while Labby-owned MCP App UIs default off and must be explicitly enabled"
    );
}

#[cfg(unix)]
fn resolve_unix_listener_config(
    transport: Transport,
    preferences: &crate::config::McpPreferences,
) -> Result<Option<HostedUnixConfig>> {
    if !matches!(transport, Transport::UnixSocket) {
        return Ok(None);
    }
    unix_listener::resolve_config(preferences, &|key| std::env::var(key).ok()).map(Some)
}

#[cfg(not(unix))]
fn resolve_unix_listener_config(
    transport: Transport,
    _preferences: &crate::config::McpPreferences,
) -> Result<Option<HostedUnixConfig>> {
    if matches!(transport, Transport::UnixSocket) {
        anyhow::bail!("unix_socket transport is unsupported on this platform");
    }
    Ok(None)
}

#[cfg(unix)]
fn unix_peer_auth_enabled(config: Option<&HostedUnixConfig>) -> bool {
    config.is_some_and(|config| config.peer_policy.enabled())
}

#[cfg(not(unix))]
fn unix_peer_auth_enabled(_config: Option<&HostedUnixConfig>) -> bool {
    false
}

#[cfg(unix)]
fn resolve_trusted_host_verifier(
    transport: Transport,
    listener: Option<&HostedUnixConfig>,
    peer_auth_enabled: bool,
) -> Result<Option<Arc<labby_auth::trusted_host::TrustedHostVerifier>>> {
    let enabled = std::env::var("LABBY_INTEGRATED_TRUSTED_HOST")
        .is_ok_and(|value| matches!(value.trim(), "1" | "true" | "TRUE"));
    if !enabled {
        return Ok(None);
    }
    if !matches!(transport, Transport::UnixSocket) || !peer_auth_enabled {
        anyhow::bail!(
            "integrated trusted-host mode requires Unix socket transport with a peer UID or GID policy"
        );
    }
    let listener =
        listener.ok_or_else(|| anyhow::anyhow!("integrated trusted-host listener is missing"))?;
    if listener.abstract_socket() {
        anyhow::bail!(
            "integrated trusted-host mode requires a pathname Unix socket, not an abstract socket"
        );
    }
    let key_id = std::env::var("LABBY_TRUSTED_HOST_CURRENT_KEY_ID")
        .context("integrated trusted-host mode requires LABBY_TRUSTED_HOST_CURRENT_KEY_ID")?;
    let public_key = std::env::var("LABBY_TRUSTED_HOST_CURRENT_PUBLIC_KEY")
        .context("integrated trusted-host mode requires LABBY_TRUSTED_HOST_CURRENT_PUBLIC_KEY")?;
    let generation = std::env::var("LABBY_TRUSTED_HOST_AUTHORITY_GENERATION")
        .context("integrated trusted-host mode requires LABBY_TRUSTED_HOST_AUTHORITY_GENERATION")?
        .parse::<u64>()
        .context("LABBY_TRUSTED_HOST_AUTHORITY_GENERATION must be an unsigned integer")?;
    let key = labby_auth::trusted_host::TrustedHostKey::from_base64url(key_id, &public_key)
        .map_err(|_| {
            anyhow::anyhow!(
                "LABBY_TRUSTED_HOST_CURRENT_PUBLIC_KEY is not a valid Ed25519 base64url key"
            )
        })?;
    let previous_key_id = std::env::var("LABBY_TRUSTED_HOST_PREVIOUS_KEY_ID").ok();
    let previous_public_key = std::env::var("LABBY_TRUSTED_HOST_PREVIOUS_PUBLIC_KEY").ok();
    let previous = match (previous_key_id, previous_public_key) {
        (None, None) => None,
        (Some(previous_key_id), Some(public_key)) => {
            if previous_key_id == key.key_id {
                anyhow::bail!("integrated trusted-host current and previous key IDs must differ");
            }
            Some(
                labby_auth::trusted_host::TrustedHostKey::from_base64url(
                    previous_key_id,
                    &public_key,
                )
                .map_err(|_| {
                    anyhow::anyhow!(
                        "LABBY_TRUSTED_HOST_PREVIOUS_PUBLIC_KEY is not a valid Ed25519 base64url key"
                    )
                })?,
            )
        }
        _ => anyhow::bail!(
            "integrated trusted-host key overlap requires both LABBY_TRUSTED_HOST_PREVIOUS_KEY_ID and LABBY_TRUSTED_HOST_PREVIOUS_PUBLIC_KEY"
        ),
    };
    let keys = std::iter::once(key).chain(previous);
    Ok(Some(Arc::new(
        labby_auth::trusted_host::TrustedHostVerifier::new(generation, keys),
    )))
}

#[cfg(not(unix))]
fn resolve_trusted_host_verifier(
    _transport: Transport,
    _listener: Option<&HostedUnixConfig>,
    _peer_auth_enabled: bool,
) -> Result<Option<Arc<labby_auth::trusted_host::TrustedHostVerifier>>> {
    if std::env::var_os("LABBY_INTEGRATED_TRUSTED_HOST").is_some() {
        anyhow::bail!("integrated trusted-host mode requires Unix socket support");
    }
    Ok(None)
}

fn should_run_stdio(transport: Transport, command: Option<&ServeCommand>) -> bool {
    matches!(transport, Transport::Stdio)
        || matches!(command, Some(ServeCommand::Mcp(McpArgs { stdio: true })))
}

fn resolve_transport(
    cli: Option<Transport>,
    command: Option<&ServeCommand>,
    env: Option<String>,
    config: Option<&str>,
) -> Result<Transport> {
    if let Some(ServeCommand::Mcp(args)) = command {
        if !args.stdio {
            anyhow::bail!("`labby serve mcp` requires `--stdio`");
        }
        return Ok(Transport::Stdio);
    }
    if let Some(transport) = cli {
        return Ok(transport);
    }
    if let Some(value) = env {
        return Transport::from_str(&value, true)
            .map_err(|err| anyhow::anyhow!("invalid LABBY_MCP_TRANSPORT value `{value}`: {err}"));
    }
    if let Some(value) = config {
        return Transport::from_str(value, true)
            .map_err(|err| anyhow::anyhow!("invalid mcp.transport value `{value}`: {err}"));
    }
    Ok(Transport::Http)
}

fn resolve_port(cli: Option<u16>, env: Option<String>, config: Option<u16>) -> Result<u16> {
    if let Some(port) = cli {
        return Ok(port);
    }
    if let Some(value) = env {
        return value
            .parse::<u16>()
            .with_context(|| format!("invalid LABBY_MCP_HTTP_PORT value `{value}`"));
    }
    Ok(config.unwrap_or(8765))
}

/// Return the bearer token if configured, or `None` for auth-free operation.
fn http_token() -> Option<String> {
    std::env::var("LABBY_MCP_HTTP_TOKEN")
        .ok()
        .filter(|value| !value.is_empty())
}

/// Check whether a host string refers to a loopback address.
///
/// Handles both bare and bracketed IPv6 (e.g. `::1` and `[::1]`).
fn is_loopback_host(host: &str) -> bool {
    let normalized = host.trim().trim_start_matches('[').trim_end_matches(']');
    matches!(normalized, "127.0.0.1" | "::1" | "localhost")
}

fn bind_addr(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn filter_registry(registry: ToolRegistry, services: &[String]) -> Result<ToolRegistry> {
    if services.is_empty() {
        return Ok(registry);
    }
    let valid: Vec<&str> = registry.services().iter().map(|e| e.name).collect();
    let unknown: Vec<&str> = services
        .iter()
        .filter(|s| !valid.contains(&s.as_str()))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        anyhow::bail!(
            "unknown service(s): {}. Valid services: {}",
            unknown.join(", "),
            valid.join(", ")
        );
    }
    let mut out = ToolRegistry::new();
    for entry in registry.services() {
        if services.iter().any(|s| s == entry.name) {
            out.register(entry.clone());
        }
    }
    Ok(out)
}

#[cfg(feature = "gateway")]
fn event_delivery_admission(
    gate: &Arc<crate::update_drain::DrainGate>,
    health: &crate::runtime_health::SubsystemHealth,
) -> Option<Arc<dyn labby_runtime::RuntimeDrainSource>> {
    let source = gate.runtime_source(crate::update_drain::DrainSource::AgentEvents);
    if source.is_none() {
        health.record_degraded(
            crate::runtime_health::AGENT_EVENTS_DELIVERY_UNAVAILABLE,
            "MCP Events delivery worker could not establish local work admission".into(),
        );
        tracing::warn!(
            subsystem = "agent_events",
            "MCP Events webhook delivery worker not started: work admission unavailable"
        );
    }
    source
}

#[cfg(all(test, feature = "gateway"))]
#[path = "serve/event_delivery_tests.rs"]
mod event_delivery_tests;

async fn run_http(
    host: &str,
    port: u16,
    bearer_token: Option<String>,
    state: AppState,
    auth_state: Option<labby_auth::state::AuthState>,
    mcp_config: &crate::config::McpPreferences,
    config_cors_origins: &[String],
    notifier: PeerNotifier,
    mount_http_mcp: bool,
    transport: Transport,
    unix_listener_config: Option<HostedUnixConfig>,
    peer_auth_enabled: bool,
    auto_update: bool,
    stage_updates: bool,
    update_gate: Arc<crate::update_drain::DrainGate>,
    background_drain: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    startup_effects: crate::update_drain::startup_effects::StartupEffects,
) -> Result<ExitCode> {
    #[cfg(feature = "gateway")]
    let code_mode_shutdown = state.gateway_manager.clone();
    #[cfg(feature = "gateway")]
    let agent_events = state.agent_events.clone();
    #[cfg(feature = "gateway")]
    let event_store = state.agent_notifications.clone();
    #[cfg(feature = "gateway")]
    let event_drain = event_store
        .is_enabled()
        .then(|| event_delivery_admission(&update_gate, &state.subsystem_health))
        .flatten();
    #[cfg(feature = "gateway")]
    if let Some(source) = &event_drain {
        match event_store.bind_event_receipts(source.clone()).await {
            Ok(evidence) if !evidence.unknown && !evidence.open => {
                // Poll/push-only local inbox work is covered by the shared
                // clone-store observer. Configured external webhook enrollment
                // still lacks its full request/DNS owner census.
                if agent_events
                    .as_ref()
                    .is_none_or(|events| !events.webhooks_enabled())
                    && source.baseline_known()
                {
                    source.mark_accounted();
                }
            }
            _ => source.mark_unknown(),
        }
    }
    #[cfg(feature = "gateway")]
    let agent_host = (
        state.config.clone(),
        Arc::clone(&state.access_runtime),
        Arc::clone(&state.file_stash_runtime),
    );
    // ── Single-master lock ────────────────────────────────────────────────────
    // Only one HTTP master instance may run per device at a time. Exits
    // immediately with a clear error if the lock is already held by another
    // process. This guard is NOT applied in stdio/MCP-only mode — `labby serve
    // mcp --stdio` may run freely alongside a running master.
    let _master_lock: std::fs::File = {
        // Keep explicitly isolated installations isolated all the way through
        // daemon ownership. This previously ignored LABBY_HOME and contended
        // with the operator's primary Labby instance even when every other
        // path had been redirected to a preview root.
        let lock_dir = std::env::var_os("LABBY_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local/state/labby");
        std::fs::create_dir_all(&lock_dir)
            .with_context(|| format!("create master lock dir {}", lock_dir.display()))?;
        let lock_path = lock_dir.join("master.lock");
        let mut lock_file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("open master lock file {}", lock_path.display()))?;
        match lock_file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                eprintln!(
                    "{}",
                    stderr_theme().error(&format!(
                        "lab: another master instance is already running on this device \
                         (lock: {}). Use 'labby mcp' for node/MCP-only mode.",
                        lock_path.display()
                    ))
                );
                std::process::exit(1);
            }
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(anyhow::Error::new(e)
                    .context(format!("acquire master lock ({})", lock_path.display())));
            }
        }
        let pid = std::process::id();
        use std::io::Write as _;
        let _write = writeln!(lock_file, "{pid}");
        tracing::info!(pid, lock_path = %lock_path.display(), "acquired master lock");
        lock_file // held alive until run_http returns — lock released on drop
    };
    // ── end single-master lock ────────────────────────────────────────────────

    #[cfg(unix)]
    let stopping = notifier.peers.stopping.clone();
    #[cfg(all(unix, feature = "gateway"))]
    let stop_deadline = {
        let stopping = stopping.clone();
        let deadline = tokio::spawn({
            let stopping = stopping.clone();
            async move {
                stopping.cancelled().await;
                tokio::time::Instant::now() + SHUTDOWN_CALL_GRACE
            }
        });
        (stopping, deadline)
    };
    // Bind once before the router captures AppState. Port zero and hostname
    // resolution must use the socket the server will actually serve.
    let (state, tcp_listener) = if matches!(transport, Transport::Http) {
        let listener = bind_http_listener(host, port).await?;
        let host = listener_host(listener.local_addr()?);
        (state.with_listener_host(host), Some(listener))
    } else {
        crate::restart_listener::release().await;
        (state, None)
    };

    // The state gets OAuth and the bearer token only as the router is built, so
    // what starts before that is told of them here.
    #[cfg(feature = "gateway")]
    let agent_host_auth = auth_state.clone().map(Arc::new);
    #[cfg(feature = "gateway")]
    let (state, agent_tokens) = {
        let own_mcp = match (&state.listener_host, &tcp_listener) {
            (Some(host), Some(listener))
                if mount_http_mcp
                    && bearer_token.is_some()
                    && state.trusted_host_verifier.is_none() =>
            {
                Some(format!("{host}:{}", listener.local_addr()?.port()))
            }
            _ => None,
        };
        state.with_agent_tokens(agent_host_auth.as_ref(), own_mcp.as_deref())
    };

    let web_assets_enabled = state.web_assets_enabled();
    let bearer_token_configured = bearer_token.is_some();
    let resource_registry = auth_state
        .as_ref()
        .map(labby_auth::state::AuthState::resource_registry);
    tracing::info!(
        subsystem = "api_server",
        phase = "router.build.start",
        bind_host = %host,
        bind_port = port,
        cors_origin_count = config_cors_origins.len(),
        http_mcp_enabled = mount_http_mcp,
        web_ui_auth_disabled = state.web_ui_auth_disabled,
        bearer_token_configured,
        "building http router"
    );
    let mut startup_effects = startup_effects;
    #[cfg(feature = "gateway")]
    if state.trusted_host_verifier.is_none()
        && let Some(installation) = state.installation_id.as_deref()
    {
        let preferences = state.config.agent_host.clone();
        let relay_tokens = agent_tokens.clone();
        let gate = crate::dispatch::agent_host::automations::AdministratorGate::new(
            Arc::clone(&state.access_runtime),
            agent_host_auth.clone(),
            bearer_token_configured,
        )
        .with_stash(Arc::clone(&state.file_stash_runtime));
        let installation = installation.to_owned();
        let public_url = state.config.public_urls().app;
        // Relay connection retries are an external effect, not local state
        // initialization. Defer their initial launch; existing relay sessions
        // and remote loans still need authoritative settlement.
        startup_effects.start_or_hold(move || {
            crate::dispatch::agent_host::relay::start(
                preferences,
                relay_tokens,
                gate,
                installation,
                public_url,
            );
        });
    }
    // Keep the same initialized application state alive only for the TCP
    // listener's private readiness observations.
    #[cfg(unix)]
    let rolling_readiness_state = Arc::new(state.clone());
    let mut effective_mcp_config = mcp_config.clone();
    effective_mcp_config.host = Some(host.to_string());
    effective_mcp_config.port = Some(port);
    #[cfg(feature = "gateway")]
    let router = build_http_router(
        state,
        bearer_token,
        auth_state,
        &effective_mcp_config,
        config_cors_origins,
        notifier,
        mount_http_mcp,
        peer_auth_enabled,
    )?;
    #[cfg(not(feature = "gateway"))]
    let router = build_http_router(
        state,
        bearer_token,
        auth_state,
        &effective_mcp_config,
        config_cors_origins,
        notifier,
        mount_http_mcp,
        peer_auth_enabled,
    )?;
    tracing::info!(
        subsystem = "api_server",
        phase = "router.build.finish",
        http_mcp_enabled = mount_http_mcp,
        "http router ready"
    );
    #[cfg(feature = "gateway")]
    let event_update_gate = Arc::clone(&update_gate);
    let listener_status = HostedListenerStatus {
        update_gate,
        #[cfg(unix)]
        background_drain: background_drain.clone(),
        #[cfg(unix)]
        stopping,
        auto_update,
        stage_updates,
        web_assets_enabled,
        bearer_token_configured,
        mount_http_mcp,
        #[cfg(unix)]
        peer_auth_enabled,
    };
    // The agent host is mounted only with credentials configured.
    #[cfg(feature = "gateway")]
    if bearer_token_configured || agent_host_auth.is_some() {
        let (config, access, stash) = agent_host;
        let gate = crate::dispatch::agent_host::automations::AdministratorGate::new(
            access,
            agent_host_auth.clone(),
            bearer_token_configured,
        )
        .with_stash(stash);
        let preferences = config.agent_host.clone();
        // AgentHost owns its admitted initialization task through shutdown,
        // even when this listener stops awaiting the resume operation.
        startup_effects
            .run_or_hold(async move {
                crate::dispatch::agent_host::resume_installation_host(
                    &preferences,
                    agent_tokens,
                    gate,
                )
                .await;
            })
            .await;
    }
    if let Some(listener) = tcp_listener.as_ref() {
        let addr = listener.local_addr()?.to_string();
        let status = listener_status.clone();
        startup_effects.start_or_hold(move || announce_tcp_ready(addr, status));
    }
    let hosted_listener = async move {
        match transport {
            Transport::Http => {
                let listener = tcp_listener.ok_or_else(|| {
                    anyhow::anyhow!("HTTP transport resolved without a bound listener")
                })?;
                serve_tcp_listener(
                    listener,
                    router,
                    listener_status,
                    #[cfg(unix)]
                    rolling_readiness_state,
                )
                .await
            }
            Transport::UnixSocket => {
                let unix_config = unix_listener_config.ok_or_else(|| {
                    anyhow::anyhow!("unix_socket transport resolved without listener configuration")
                })?;
                serve_unix_listener(unix_config, router, listener_status).await
            }
            Transport::Stdio => {
                anyhow::bail!("stdio transport reached hosted listener startup unexpectedly")
            }
        }
    };
    // A future qualified quarantine can reach the listener with selected
    // startup effects still held. The listener owns this waiter: exit before
    // release discards the callbacks instead of launching them after shutdown.
    let hosted_listener = async move {
        tokio::pin!(hosted_listener);
        tokio::select! {
            biased;
            result = &mut hosted_listener => result,
            () = startup_effects.start_after_admission() => hosted_listener.await,
        }
    };
    #[cfg(feature = "gateway")]
    let event_worker = agent_events
        .filter(|events| events.webhooks_enabled())
        .zip(event_drain.clone())
        .map(|(events, drain)| {
            let cancel = tokio_util::sync::CancellationToken::new();
            let guard = cancel.clone().drop_guard();
            let worker_gate = Arc::clone(&event_update_gate);
            let worker = tokio::spawn(async move {
                worker_gate
                    .run_owned_after_startup_admission(
                        &cancel,
                        events.run_with_drain(cancel.clone(), Some(drain)),
                    )
                    .await;
            });
            (guard, worker)
        });
    let hosted_result = if let Some(registry) = resource_registry {
        tokio::select! {
            result = hosted_listener => result,
            never = prune_resource_leases(registry, background_drain) => match never {},
        }
    } else {
        hosted_listener.await
    };
    #[cfg(feature = "gateway")]
    if let Some((guard, worker)) = event_worker {
        drop(guard);
        worker
            .await
            .context("join the MCP Events delivery worker")?;
    }
    #[cfg(feature = "gateway")]
    if let Some(manager) = code_mode_shutdown {
        // Scripts share the time that calls get; one without a connection, such
        // as a background run, is not seen by the listener.
        #[cfg(unix)]
        let deadline = {
            let (stopping, deadline) = stop_deadline;
            let now = tokio::time::Instant::now();
            if stopping.is_cancelled() {
                deadline.await.unwrap_or(now)
            } else {
                deadline.abort();
                now + SHUTDOWN_CALL_GRACE
            }
        };
        #[cfg(not(unix))]
        let deadline = tokio::time::Instant::now() + SHUTDOWN_CALL_GRACE;
        finish_code_mode_runs(
            manager.shutdown_code_mode_runner_pool(),
            tokio::time::sleep_until(deadline),
        )
        .await;
    }
    #[cfg(feature = "gateway")]
    crate::dispatch::agent_host::relay::shut_down().await;
    #[cfg(feature = "gateway")]
    crate::dispatch::agent_host::shutdown_installation_host().await;
    #[cfg(feature = "gateway")]
    if let Some(source) = &event_drain {
        if hosted_result.is_ok()
            && matches!(event_store.event_receipt_snapshot().await,
            Ok(evidence) if !evidence.unknown && !evidence.open)
        {
            source.mark_shutdown_settled();
        } else {
            source.mark_unknown();
        }
    }
    hosted_result?;
    Ok(ExitCode::SUCCESS)
}

/// Time a stopping server gives to calls and scripts that still run.
const SHUTDOWN_CALL_GRACE: Duration = Duration::from_secs(30);
/// Time to put idle runners away once nothing waits for a script any more.
#[cfg(feature = "gateway")]
const CODE_MODE_STOP_GRACE: Duration = Duration::from_secs(1);

/// Wait for RUNS, the drain of the Code Mode runner pool, until STOP and a
/// moment more. A script that still runs then ends with the process.
#[cfg(feature = "gateway")]
async fn finish_code_mode_runs(runs: impl Future<Output = ()>, stop: impl Future<Output = ()>) {
    tokio::pin!(runs);
    tokio::select! {
        () = &mut runs => return,
        () = stop => {}
    }
    if tokio::time::timeout(CODE_MODE_STOP_GRACE, runs)
        .await
        .is_err()
    {
        tracing::warn!(
            surface = "dispatch",
            service = "code_mode",
            action = "pool.shutdown",
            "Code Mode scripts are still running at process exit and are cut"
        );
    }
}

#[cfg(all(test, feature = "gateway"))]
mod finish_code_mode_runs_tests;

async fn prune_resource_leases(
    registry: labby_auth::resource_registry::ResourceRegistry,
    drain: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
) -> std::convert::Infallible {
    let mut interval = tokio::time::interval(Duration::from_secs(30));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let _lease = match drain.as_ref() {
            Some(source) => match source.enter() {
                Some(lease) => Some(lease),
                None => continue,
            },
            None => None,
        };
        let pruned = registry.prune_expired_resource_leases(std::time::SystemTime::now());
        if pruned > 0 {
            tracing::debug!(
                resource_lease_count = registry.lease_count(),
                pruned_resource_lease_count = pruned,
                "expired OAuth resource leases pruned"
            );
        }
    }
}

#[derive(Clone)]
struct HostedListenerStatus {
    update_gate: Arc<crate::update_drain::DrainGate>,
    #[cfg(unix)]
    background_drain: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    #[cfg(unix)]
    stopping: tokio_util::sync::CancellationToken,
    auto_update: bool,
    stage_updates: bool,
    web_assets_enabled: bool,
    bearer_token_configured: bool,
    mount_http_mcp: bool,
    #[cfg(unix)]
    peer_auth_enabled: bool,
}

fn notify_systemd_ready(service: &'static str) {
    #[cfg(all(feature = "systemd", unix))]
    {
        if std::env::var_os("NOTIFY_SOCKET").is_some() {
            if let Err(error) = sd_notify::notify(&[sd_notify::NotifyState::Ready]) {
                tracing::warn!(
                    surface = "api",
                    service,
                    action = "sd_notify.error",
                    error = %error,
                    "sd_notify failed"
                );
            } else {
                tracing::info!(
                    surface = "api",
                    service,
                    action = "sd_notify.ready",
                    "systemd READY=1 sent"
                );
            }
        }
    }
    #[cfg(not(all(feature = "systemd", unix)))]
    let _ = service;
}

/// The SIGUSR1 stream opened by [`hold_reload_signal`].
#[cfg(unix)]
static EARLY_RELOAD_SIGNAL: std::sync::Mutex<Option<tokio::signal::unix::Signal>> =
    std::sync::Mutex::new(None);

/// Catch SIGUSR1 from now on when `args` run `labby serve`. The supervisor
/// accepts a reload as soon as the process exists, and the signal's default
/// action ends the process. One that arrives during the start is applied once
/// the listener is ready.
///
/// `main` calls this first: argument parsing alone takes noticeable time in a
/// debug build. Another command with a `serve` argument merely ignores the
/// signal. Programs Labby starts are unaffected, since a caught signal gets its
/// default action back in them.
pub fn hold_reload_signal(args: impl IntoIterator<Item = std::ffi::OsString>) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        if !args.into_iter().skip(1).any(|arg| arg == "serve") {
            return;
        }
        // Tokio registers a signal only inside a runtime. The registration and
        // the stream belong to the process, so they outlive this small one,
        // which starts no thread. Tracing is not set up yet:
        // `wait_for_reload_signals` registers again when nothing is held here,
        // and reports the error.
        let held = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .and_then(|runtime| {
                let _context = runtime.enter();
                signal(SignalKind::user_defined1())
            });
        *EARLY_RELOAD_SIGNAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = held.ok();
    }
    #[cfg(not(unix))]
    let _ = args;
}

#[cfg(unix)]
async fn wait_for_reload_signals(
    transport: &'static str,
    background_drain: Option<&Arc<dyn labby_runtime::RuntimeDrainSource>>,
) -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let held = EARLY_RELOAD_SIGNAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    let mut sigusr1 = match held {
        Some(held) => held,
        None => {
            signal(SignalKind::user_defined1()).context("failed to register SIGUSR1 handler")?
        }
    };
    loop {
        sigusr1.recv().await;
        let Some((source, lease)) =
            background_drain.and_then(|source| source.enter().map(|lease| (source, lease)))
        else {
            tracing::warn!(
                surface = "api",
                service = transport,
                action = "config.reload",
                "SIGUSR1 reload refused while rolling update admission is closed; retry after release"
            );
            continue;
        };
        tracing::info!(
            surface = "api",
            service = transport,
            action = "config.reload",
            "SIGUSR1 received; config reload triggered",
        );
        // The helper may leave actual reload completion in a detached task.
        // Withdraw proof before dropping the caller's lease unless completion
        // was acknowledged, including cancellation while awaiting reload.
        struct ReloadObservation<'a> {
            source: &'a dyn labby_runtime::RuntimeDrainSource,
            _lease: Arc<dyn labby_runtime::RuntimeDrainLease>,
            completed: bool,
        }
        impl Drop for ReloadObservation<'_> {
            fn drop(&mut self) {
                if !self.completed {
                    self.source.mark_unknown();
                }
            }
        }
        let mut observation = ReloadObservation {
            source: source.as_ref(),
            _lease: lease,
            completed: false,
        };
        observation.completed = reload_on_signal().await;
    }
}

/// Run the same reconcile as `gateway.reload`: re-read `config.toml`, rebuild
/// the upstream pool when its settings changed, and log the outcome. The reload
/// runs in its own task, so a shutdown signal arriving meanwhile cannot drop it
/// halfway. Sections outside the gateway still apply only on restart.
#[cfg(all(unix, feature = "gateway"))]
async fn reload_on_signal() -> bool {
    reload_gateway_on_signal(crate::dispatch::gateway::current_gateway_manager()).await
}

/// Keep a copy of `config.toml` once serve accepted it, so a later broken edit
/// can fall back to it at startup.
fn remember_last_good_config(path: &Path) {
    if let Err(error) = crate::config::remember_last_good_config(path) {
        tracing::warn!(
            surface = "cli",
            action = "config.last_good",
            error = %format!("{error:#}"),
            "config.toml was not saved as config.toml.last-good"
        );
    }
}

/// Remove the temporary files that killed Labby processes left in the
/// installation root. They can hold copies of `config.toml` and `.env`.
fn remove_abandoned_temporary_files(root: &Path) {
    let cleanup = match labby_runtime::private_temp::remove_abandoned(root) {
        Ok(cleanup) => cleanup,
        Err(error) => {
            tracing::warn!(
                subsystem = "startup",
                phase = "temporary_files.cleanup",
                %error,
                "could not look for leftover temporary files in the Labby home"
            );
            return;
        }
    };
    if cleanup.removed > 0 {
        tracing::info!(
            subsystem = "startup",
            phase = "temporary_files.cleanup",
            removed = cleanup.removed,
            "removed temporary files left by an interrupted write"
        );
    }
    if cleanup.failed > 0 {
        tracing::warn!(
            subsystem = "startup",
            phase = "temporary_files.cleanup",
            failed = cleanup.failed,
            "some leftover temporary files in the Labby home could not be removed"
        );
    }
    if cleanup.unattributed > 0 {
        tracing::warn!(
            subsystem = "startup",
            phase = "temporary_files.cleanup",
            kept = cleanup.unattributed,
            "the Labby home holds .tmpXXXXXX files that an earlier Labby version or another program left; they are kept, so check them and delete those you do not need"
        );
    }
}

#[cfg(all(unix, feature = "gateway"))]
async fn reload_gateway_on_signal(manager: Option<Arc<GatewayManager>>) -> bool {
    let Some(manager) = manager else {
        tracing::warn!(
            surface = "api",
            action = "config.reload",
            "SIGUSR1 reload skipped: this process has no gateway; restart to apply config.toml"
        );
        return true;
    };
    match manager
        .reload_with_origin_detached(Some("sigusr1"), None, Duration::from_secs(20))
        .await
    {
        Ok(outcome) => {
            tracing::info!(
                surface = "api",
                action = "config.reload",
                completed = outcome.completed,
                "SIGUSR1 reload applied gateway settings from config.toml"
            );
            outcome.completed
        }
        Err(error) => {
            tracing::warn!(
                surface = "api",
                action = "config.reload",
                error = %error,
                "SIGUSR1 reload failed; the running gateway keeps its previous config"
            );
            false
        }
    }
}

#[cfg(all(unix, not(feature = "gateway")))]
async fn reload_on_signal() -> bool {
    tracing::warn!(
        surface = "api",
        action = "config.reload",
        "SIGUSR1 reload skipped: this build has no gateway; restart to apply config.toml"
    );
    true
}

// `GatewayManager::new` is a testkit constructor.
#[cfg(all(test, unix, feature = "gateway", feature = "proxy-testkit"))]
mod reload_signal_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use crate::dispatch::gateway::manager::{GatewayManager, GatewayRuntimeHandle};

    #[tokio::test]
    async fn sigusr1_reload_applies_a_widened_upstream_timeout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let upstream = "[[upstream]]\nname = \"alpha\"\nurl = \"http://127.0.0.1:9/mcp\"\n";
        std::fs::write(&path, upstream).expect("write config");
        let manager = Arc::new(GatewayManager::new(
            path.clone(),
            GatewayRuntimeHandle::default(),
        ));
        manager
            .reload_with_origin(None, None)
            .await
            .expect("first reload");
        std::fs::write(
            &path,
            format!("upstream_request_timeout_ms = 300000\n{upstream}"),
        )
        .expect("widen timeout");
        assert!(super::reload_gateway_on_signal(Some(Arc::clone(&manager))).await);

        let pool = manager.current_pool().await.expect("pool");
        assert_eq!(pool.request_timeout(), Duration::from_mins(5));
    }
}

#[cfg(unix)]
async fn wait_for_shutdown_signal(transport: &'static str) -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut sigterm =
        signal(SignalKind::terminate()).context("failed to register SIGTERM handler")?;
    tokio::select! {
        _ = sigterm.recv() => {}
        result = tokio::signal::ctrl_c() => {
            result.context("failed to register Ctrl-C handler")?;
        }
    }
    tracing::info!(
        surface = "api",
        service = transport,
        action = "shutdown.signal",
        "shutdown signal received; stopping server"
    );
    Ok(())
}

#[cfg(unix)]
async fn hosted_shutdown(
    transport: &'static str,
    auto_update: bool,
    stage_updates: bool,
    update_gate: &Arc<crate::update_drain::DrainGate>,
    background_drain: Option<&Arc<dyn labby_runtime::RuntimeDrainSource>>,
) -> Result<()> {
    let result = tokio::select! {
        result = wait_for_shutdown_signal(transport) => result,
        result = wait_for_reload_signals(transport, background_drain) => result,
        () = crate::self_update::server_update_loop(stage_updates), if auto_update => Ok(()),
    };
    if result.is_ok() {
        update_gate.begin_maintenance_shutdown().await;
    }
    update_gate.clear_application_readiness();
    // Before the drain: systemd signals the agents together with Labby, and
    // clients still hear why their replies end.
    #[cfg(feature = "gateway")]
    crate::dispatch::agent_host::shutdown_installation_host().await;
    result
}

#[cfg(unix)]
async fn run_until_shutdown<F, S>(
    server: F,
    stop: tokio::sync::oneshot::Sender<()>,
    shutdown: S,
    stopping: &tokio_util::sync::CancellationToken,
    drain_timeout: Duration,
) -> Result<()>
where
    F: Future<Output = std::io::Result<()>>,
    S: Future<Output = Result<()>>,
{
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => { result?; }
        result = shutdown => {
            result?;
            let _ = stop.send(());
            // Subscriptions never end by themselves; without this each
            // restart would wait out the whole drain.
            stopping.cancel();
            match tokio::time::timeout(drain_timeout, &mut server).await {
                Ok(result) => result?,
                Err(_) => tracing::warn!("server drain deadline reached; closing remaining connections"),
            }
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod update_shutdown_tests {
    use super::*;

    #[tokio::test]
    async fn update_shutdown_signals_the_listener_and_waits_for_drain() {
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let drained = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = drained.clone();
        let server = async move {
            stopped.await.unwrap();
            tokio::task::yield_now().await;
            observed.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        };
        run_until_shutdown(
            server,
            stop,
            std::future::ready(Ok(())),
            &tokio_util::sync::CancellationToken::new(),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert!(drained.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn update_shutdown_does_not_wait_forever_for_long_lived_connections() {
        let (stop, _stopped) = tokio::sync::oneshot::channel();
        run_until_shutdown(
            std::future::pending(),
            stop,
            std::future::ready(Ok(())),
            &tokio_util::sync::CancellationToken::new(),
            Duration::ZERO,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn verified_update_drains_before_supervisor_restart_oracle() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let drained = Arc::new(AtomicBool::new(false));
        let server_drained = Arc::clone(&drained);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let server = async move {
            let _ = stopped.await;
            server_drained.store(true, Ordering::SeqCst);
            Ok(())
        };
        let mut outcomes = std::collections::VecDeque::from([
            Ok(serde_json::json!({"installed": false})),
            Ok(serde_json::json!({"installed": true, "version": "v-next"})),
        ]);
        let update = async {
            crate::self_update::wait_for_installed_update(
                || std::future::ready(outcomes.pop_front().expect("bounded update checks")),
                Duration::ZERO,
                Duration::ZERO,
            )
            .await;
            Ok(())
        };

        let stopping = tokio_util::sync::CancellationToken::new();
        run_until_shutdown(server, stop, update, &stopping, Duration::from_secs(1))
            .await
            .unwrap();
        assert!(stopping.is_cancelled(), "subscriptions were told to end");
        assert!(
            outcomes.is_empty(),
            "the verified installed result ended polling"
        );
        assert!(
            drained.load(Ordering::SeqCst),
            "listener drained before return"
        );

        let supervisor_started_replacement = drained.load(Ordering::SeqCst);
        assert!(
            supervisor_started_replacement,
            "a supervisor may restart only after the old listener drains"
        );
    }
}

async fn bind_http_listener(host: &str, port: u16) -> Result<tokio::net::TcpListener> {
    let addr = bind_addr(host, port);
    tracing::info!(
        subsystem = "api_server",
        phase = "listener.bind.start",
        addr,
        transport = "http",
        "binding HTTP listener"
    );
    let listener = match crate::restart_listener::take(&addr).await {
        Some(listener) => listener,
        None => tokio::net::TcpListener::bind(&addr)
            .await
            .map_err(|error| port_holder::bind_error(error, &addr, port))?,
    };
    // Port zero asks for a new port at each start.
    if port != 0 {
        crate::restart_listener::keep(&listener);
    }
    Ok(listener)
}

/// Host part of the URL that reaches a listener bound to `address`. A wildcard
/// bind is reached over loopback.
fn listener_host(address: SocketAddr) -> String {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.to_string(),
        IpAddr::V6(ip) if ip.is_unspecified() => format!("[{}]", Ipv6Addr::LOCALHOST),
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    }
}

#[cfg(test)]
mod listener_host_tests {
    #[test]
    fn preserves_specific_addresses_and_normalizes_wildcards() {
        for (address, expected) in [
            ("127.0.0.1:9123", "127.0.0.1"),
            ("192.0.2.42:9123", "192.0.2.42"),
            ("0.0.0.0:9123", "127.0.0.1"),
            ("[::1]:9123", "[::1]"),
            ("[2001:db8::42]:9123", "[2001:db8::42]"),
            ("[::]:9123", "[::1]"),
        ] {
            assert_eq!(super::listener_host(address.parse().unwrap()), expected);
        }
    }
}

/// How long a stop waits for the first request of a connection that was
/// accepted just before it.
#[cfg(unix)]
const FIRST_REQUEST_GRACE: Duration = Duration::from_secs(1);

fn announce_tcp_ready(addr: String, status: HostedListenerStatus) {
    let HostedListenerStatus {
        web_assets_enabled,
        bearer_token_configured,
        mount_http_mcp,
        ..
    } = status.clone();
    notify_systemd_ready("http");
    tracing::info!(
        subsystem = "api_server",
        phase = "ready",
        addr,
        transport = "http",
        pid = std::process::id(),
        route = "/v1,/health,/ready",
        bearer_token_configured,
        "api server ready"
    );
    tracing::info!(
        subsystem = "web_server",
        phase = if web_assets_enabled {
            "ready"
        } else {
            "disabled"
        },
        addr,
        transport = "http",
        pid = std::process::id(),
        route = "/",
    );
    tracing::info!(
        subsystem = "mcp_server",
        phase = if mount_http_mcp { "ready" } else { "disabled" },
        addr,
        pid = std::process::id(),
        route = "/mcp",
        transport = "http",
    );
    tracing::info!(
        subsystem = "startup",
        phase = "ready",
        addr,
        transport = "http",
        pid = std::process::id(),
        web_server_enabled = web_assets_enabled,
        mcp_server_enabled = mount_http_mcp,
        "labby serve ready"
    );
}

async fn serve_tcp_listener(
    listener: tokio::net::TcpListener,
    router: axum::Router,
    status: HostedListenerStatus,
    #[cfg(unix)] readiness_state: Arc<AppState>,
) -> Result<()> {
    // Install a listener-owned local predicate, not a permanent ready bit.
    #[cfg(unix)]
    let _readiness = status.update_gate.attach_readiness_state(&readiness_state);

    // Without this each small answer that follows another waits for the
    // client's delayed acknowledgement: 40 ms for every key in a terminal.
    let listener = axum::serve::ListenerExt::tap_io(LoggedTcpListener(listener), |stream| {
        if let Err(error) = stream.set_nodelay(true) {
            tracing::debug!(%error, "could not set TCP_NODELAY");
        }
    });
    #[cfg(unix)]
    {
        use std::future::IntoFuture;
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let (gate, listener) = stop_gate::gate(listener);
        let listener = BoundedListener::new(listener, ConnectionLimits::for_process());
        let server = axum::serve(
            listener,
            bounded_service_with_drain(router, Arc::clone(&status.update_gate)),
        )
        .with_graceful_shutdown(async {
            let _ = stopped.await;
            gate.close(FIRST_REQUEST_GRACE).await;
        })
        .into_future();
        run_until_shutdown(
            server,
            stop,
            hosted_shutdown(
                "http",
                status.auto_update,
                status.stage_updates,
                &status.update_gate,
                status.background_drain.as_ref(),
            ),
            &status.stopping,
            SHUTDOWN_CALL_GRACE,
        )
        .await?;
    }
    #[cfg(not(unix))]
    {
        let _ = (status.auto_update, status.stage_updates);
        let listener = BoundedListener::new(listener, ConnectionLimits::for_process());
        let service = bounded_service_with_drain(router, Arc::clone(&status.update_gate));
        axum::serve(listener, service).await?;
    }
    Ok(())
}

#[cfg(unix)]
async fn serve_unix_listener(
    config: HostedUnixConfig,
    mut router: axum::Router,
    status: HostedListenerStatus,
) -> Result<()> {
    let HostedListenerStatus {
        web_assets_enabled,
        bearer_token_configured,
        mount_http_mcp,
        peer_auth_enabled,
        ..
    } = status.clone();
    let socket_kind = if config.abstract_socket() {
        "abstract"
    } else {
        "filesystem"
    };
    tracing::info!(
        subsystem = "api_server",
        phase = "listener.bind.start",
        transport = "unix_socket",
        socket_kind,
        socket_mode = ?config.mode(),
        socket_uid = ?config.owner_uid(),
        socket_gid = ?config.owner_gid(),
        peer_auth_enabled,
        "binding Unix-domain listener"
    );
    let listener = unix_listener::bind(&config).await?;

    router = router.layer(axum::Extension(unix_listener::loopback_connect_info()));
    if peer_auth_enabled {
        router = router.layer(axum::middleware::from_fn(unix_listener::inject_peer_auth));
    }

    notify_systemd_ready("unix_socket");
    tracing::info!(
        subsystem = "api_server",
        phase = "ready",
        transport = "unix_socket",
        socket_kind,
        pid = std::process::id(),
        route = "/v1,/health,/ready",
        bearer_token_configured,
        peer_auth_enabled,
        "api server ready"
    );
    tracing::info!(
        subsystem = "web_server",
        phase = if web_assets_enabled {
            "ready"
        } else {
            "disabled"
        },
        transport = "unix_socket",
        socket_kind,
        pid = std::process::id(),
        route = "/",
    );
    tracing::info!(
        subsystem = "mcp_server",
        phase = if mount_http_mcp { "ready" } else { "disabled" },
        transport = "unix_socket",
        socket_kind,
        pid = std::process::id(),
        route = "/mcp",
    );
    tracing::info!(
        subsystem = "startup",
        phase = "ready",
        transport = "unix_socket",
        socket_kind,
        pid = std::process::id(),
        web_server_enabled = web_assets_enabled,
        mcp_server_enabled = mount_http_mcp,
        "labby serve ready"
    );

    // Unix-socket and integrated topologies are outside the controller's
    // supported standalone TCP readiness contract.

    use std::future::IntoFuture;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let (gate, listener) = stop_gate::gate(listener);
    let listener = BoundedListener::new(listener, ConnectionLimits::for_process());
    let server = axum::serve(
        listener,
        bounded_service_with_drain(router, Arc::clone(&status.update_gate)),
    )
    .with_graceful_shutdown(async {
        let _ = stopped.await;
        gate.close(FIRST_REQUEST_GRACE).await;
    })
    .into_future();
    run_until_shutdown(
        server,
        stop,
        hosted_shutdown(
            "unix_socket",
            status.auto_update,
            status.stage_updates,
            &status.update_gate,
            status.background_drain.as_ref(),
        ),
        &status.stopping,
        SHUTDOWN_CALL_GRACE,
    )
    .await?;
    Ok(())
}

#[cfg(not(unix))]
async fn serve_unix_listener(
    _config: HostedUnixConfig,
    _router: axum::Router,
    _status: HostedListenerStatus,
) -> Result<()> {
    anyhow::bail!("unix_socket transport is unsupported on this platform")
}

async fn log_mcp_request(
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    // Mark the proof secret before passing the request to the SDK.
    #[cfg(feature = "gateway")]
    {
        let name = crate::dispatch::agent_messages::proof::SESSION_KEY_HEADER;
        for (header, value) in req.headers_mut() {
            if header == name {
                value.set_sensitive(true);
            }
        }
    }
    #[cfg(not(feature = "gateway"))]
    let _ = &mut req;
    fn bounded_header(
        headers: &axum::http::HeaderMap,
        name: &str,
        max_chars: usize,
    ) -> Option<String> {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .chars()
                    .filter(|character| !character.is_control())
                    .take(max_chars)
                    .collect()
            })
    }

    let method =
        crate::api::route_observability::loggable_client_value(req.method().as_str()).into_owned();
    // Query and credential values remain opaque. Transport observability keeps
    // non-secret protocol/correlation evidence, fingerprints session ids, and
    // records header names so client behavior is debuggable without logging
    // bearer tokens, cookies, API keys, or arbitrary request bodies.
    // Relay tickets are bearer-like; never log one.
    let path =
        crate::api::route_observability::loggable_request_path(req.uri().path()).into_owned();
    let query_present = req.uri().query().is_some();
    let headers = req.headers();
    let mcp_session = bounded_header(headers, "mcp-session-id", 512);
    let mcp_session_present = mcp_session.is_some();
    let mcp_session_key = mcp_session.as_deref().map(labby_auth::util::fingerprint);
    let authorization_present = headers.contains_key(axum::http::header::AUTHORIZATION);
    let user_agent = bounded_header(headers, axum::http::header::USER_AGENT.as_str(), 512)
        .unwrap_or_else(|| "<none>".to_string());
    let origin = bounded_header(headers, axum::http::header::ORIGIN.as_str(), 512)
        .unwrap_or_else(|| "<none>".to_string());
    let host = bounded_header(headers, axum::http::header::HOST.as_str(), 512)
        .unwrap_or_else(|| "<none>".to_string());
    let mcp_protocol_version = bounded_header(headers, "mcp-protocol-version", 128)
        .unwrap_or_else(|| "<none>".to_string());
    let x_request_id =
        bounded_header(headers, "x-request-id", 256).unwrap_or_else(|| "<none>".to_string());
    let traceparent =
        bounded_header(headers, "traceparent", 256).unwrap_or_else(|| "<none>".to_string());
    let content_type = bounded_header(headers, axum::http::header::CONTENT_TYPE.as_str(), 256)
        .unwrap_or_else(|| "<none>".to_string());
    let accept = bounded_header(headers, axum::http::header::ACCEPT.as_str(), 512)
        .unwrap_or_else(|| "<none>".to_string());
    let content_length = bounded_header(headers, axum::http::header::CONTENT_LENGTH.as_str(), 64)
        .and_then(|value| value.parse::<u64>().ok());
    let header_count = headers.len();
    let mut header_names = headers
        .keys()
        .map(|name| name.as_str().chars().take(64).collect::<String>())
        .collect::<Vec<_>>();
    header_names.sort_unstable();
    header_names.dedup();
    let header_names_truncated = header_names.len() > 64;
    header_names.truncate(64);

    tracing::info!(
        surface = "mcp",
        subsystem = "mcp_server",
        action = "http_request",
        method = %method,
        path = %path,
        query_present,
        mcp_session_present,
        mcp_session_key = mcp_session_key.as_deref().unwrap_or("<none>"),
        authorization_present,
        user_agent = %user_agent,
        origin = %origin,
        host = %host,
        mcp_protocol_version = %mcp_protocol_version,
        x_request_id = %x_request_id,
        traceparent = %traceparent,
        content_type = %content_type,
        accept = %accept,
        content_length,
        header_count,
        header_names_truncated,
        header_names = ?header_names,
        "incoming MCP HTTP request"
    );

    next.run(req).await
}

/// Mount the MCP files-extension relay (`{base}/labby-files/{ticket}`) beside
/// an MCP route, so relayed targets resolve under the address its callers use.
/// The route's own authentication layers apply to it.
fn with_files_relay_route<S: Clone + Send + Sync + 'static>(
    router: axum::Router<S>,
    base: &str,
    state: &AppState,
    #[cfg(feature = "gateway")] route_scope: crate::mcp::route_scope::McpRouteScope,
) -> axum::Router<S> {
    #[cfg(feature = "gateway")]
    {
        let runtime = crate::mcp::files_relay::RelayRuntime {
            manager: state.gateway_manager.clone(),
            route_scope,
            access_runtime: Arc::clone(&state.access_runtime),
        };
        let path = format!(
            "{}/{}/{{ticket}}",
            base.trim_end_matches('/'),
            crate::mcp::files_relay::RELAY_SEGMENT
        );
        router.route(
            &path,
            axum::routing::any(move |request: axum::extract::Request| {
                crate::mcp::files_relay::serve(runtime.clone(), request)
            }),
        )
    }
    #[cfg(not(feature = "gateway"))]
    {
        let _ = (base, state);
        router
    }
}

pub(crate) fn build_http_router(
    state: AppState,
    bearer_token: Option<String>,
    auth_state: Option<labby_auth::state::AuthState>,
    mcp_config: &crate::config::McpPreferences,
    config_cors_origins: &[String],
    notifier: PeerNotifier,
    mount_http_mcp: bool,
    external_auth_configured: bool,
) -> Result<axum::Router> {
    let mcp_router = if mount_http_mcp {
        // Build the MCP streamable HTTP service in the serve path (not in the
        // router module) to avoid an api->mcp dependency.
        let mcp_service = build_mcp_service(&state, mcp_config, notifier.clone())?;
        Some(
            with_files_relay_route(
                axum::Router::new(),
                "/mcp",
                &state,
                #[cfg(feature = "gateway")]
                crate::mcp::route_scope::McpRouteScope::Root,
            )
            .nest_service("/mcp", mcp_service)
            .layer(axum::middleware::from_fn(
                crate::mcp::origin_guard::reject_ambiguous_origin,
            ))
            .layer(axum::middleware::from_fn(log_mcp_request)),
        )
    } else {
        None
    };
    #[cfg(feature = "gateway")]
    let protected_mcp_routers = build_protected_mcp_routers(&state, mcp_config, notifier)?;
    #[cfg(not(feature = "gateway"))]
    let protected_mcp_routers: Option<std::collections::HashMap<String, axum::Router>> = None;
    let state = if let Some(routers) = protected_mcp_routers {
        state.with_protected_mcp_routers(routers)
    } else {
        state
    };

    Ok(crate::api::router::build_router_with_external_auth(
        state,
        bearer_token,
        auth_state,
        mcp_router,
        config_cors_origins,
        external_auth_configured,
    ))
}

/// The first locally preparable gateway topology is deliberately narrow.
#[cfg(feature = "gateway")]
fn require_local_gateway_startup(
    config: &LabConfig,
    transport: Transport,
    suppress_upstream_runtime: bool,
    integrated_trusted_host: bool,
    aggregate_proxy: bool,
) -> Result<()> {
    anyhow::ensure!(
        matches!(transport, Transport::Http)
            && !suppress_upstream_runtime
            && !integrated_trusted_host
            && !aggregate_proxy,
        "quarantined gateway initialization requires standalone HTTP"
    );
    anyhow::ensure!(
        config.openapi.specs.is_empty()
            && matches!(
                config.gateway_import_mode,
                crate::config::GatewayImportMode::Off
            ),
        "quarantined gateway initialization requires no OpenAPI specs and gateway import off"
    );
    Ok(())
}

#[cfg(all(test, feature = "gateway"))]
#[path = "serve/gateway_startup_tests.rs"]
mod gateway_startup_tests;

/// The initial pool must use the same owner admission as replacement pools.
#[cfg(feature = "gateway")]
fn initial_gateway_pool(
    config: &LabConfig,
    source: Arc<dyn labby_runtime::RuntimeDrainSource>,
) -> crate::dispatch::upstream::pool::UpstreamPool {
    crate::dispatch::upstream::pool::UpstreamPool::new()
        .with_request_timeout(config.upstream_request_timeout())
        .with_relay_timeout(config.upstream_relay_timeout())
        .with_in_process_connector(crate::composition::in_process_connector())
        .with_rolling_source(Some(source))
}

#[cfg(feature = "gateway")]
async fn build_gateway_runtime(
    config: &LabConfig,
    health: &crate::runtime_health::SubsystemHealth,
    auth_config: &labby_auth::config::AuthConfig,
    transport: Transport,
    spawn_depth: Option<u32>,
    suppress_upstream_runtime: bool,
    registry: ToolRegistry,
    notifier: PeerNotifier,
    resource_registry: Option<labby_auth::resource_registry::ResourceRegistry>,
    integrated_trusted_host: bool,
    oauth_theme: CliTheme,
    update_gate: Arc<crate::update_drain::DrainGate>,
    background_drain: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    startup_effects: &mut crate::update_drain::startup_effects::StartupEffects,
    background_workers: &mut crate::update_drain::owned_worker::OwnedBackgroundWorkers,
) -> Result<Arc<GatewayManager>> {
    let aggregate_proxy =
        std::env::var_os("LABBY_MCP_PROXY_AGGREGATE").as_deref() == Some(std::ffi::OsStr::new("1"));
    let defer_recovery = !startup_effects.can_start_eagerly();
    if defer_recovery {
        // Refuse an unqualified topology before opening any gateway stores,
        // fetching specs, starting upstream recovery, or discovering imports.
        require_local_gateway_startup(
            config,
            transport,
            suppress_upstream_runtime,
            integrated_trusted_host,
            aggregate_proxy,
        )?;
    }
    // Establish both owners before constructing the first pool. A duplicate
    // or missing registration cannot be treated as accounted work.
    let code_mode_drain = update_gate
        .runtime_source(crate::update_drain::DrainSource::CodeMode)
        .context("Code Mode update admission owner unavailable")?;
    let upstream_drain = update_gate
        .runtime_source(crate::update_drain::DrainSource::UpstreamRuntime)
        .context("upstream update admission owner unavailable")?;
    let gateway_runtime = GatewayRuntimeHandle::default();
    let upstream_oauth_runtime = if suppress_upstream_runtime {
        tracing::info!(
            subsystem = "gateway_client",
            phase = "oauth.runtime.disabled",
            transport = ?transport,
            spawn_depth,
            "upstream oauth runtime skipped because stdio recursion guard is active"
        );
        None
    } else {
        let upstream_oauth_key = std::env::var("LABBY_OAUTH_ENCRYPTION_KEY").ok();
        if matches!(transport, Transport::Stdio) {
            crate::oauth::upstream_stdio::build_stdio_upstream_oauth_runtime_with_theme(
                &config.upstream,
                auth_config,
                upstream_oauth_key.as_deref(),
                oauth_theme,
            )
            .await?
        } else {
            crate::oauth::upstream::runtime::build_upstream_oauth_runtime(
                &config.upstream,
                auth_config,
                upstream_oauth_key.as_deref(),
            )
            .await?
        }
    };
    tracing::info!(
        subsystem = "gateway_client",
        phase = "discovery.lazy.start",
        upstream_count = config.upstream.len(),
        oauth_upstream_count = config
            .upstream
            .iter()
            .filter(|upstream| upstream.oauth.is_some())
            .count(),
        "preparing lazy upstream gateway catalog"
    );
    crate::config::set_process_code_mode_enabled(config.code_mode.enabled);
    let usage_store = if crate::config::usage_telemetry_enabled() {
        match labby_gateway::usage::UsageStore::open(crate::config::usage_db_path()?).await {
            Ok(store) => Some(Arc::new(store)),
            Err(error) => {
                health.record_degraded(
                    crate::runtime_health::USAGE_TELEMETRY_UNAVAILABLE,
                    format!(
                        "usage telemetry is disabled because its store failed to open: {error}"
                    ),
                );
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
            health.record_degraded(
                crate::runtime_health::TASK_ROUTES_UNAVAILABLE,
                format!("MCP task acknowledgement is disabled: {error}"),
            );
            tracing::error!(error = %error, "task route store unavailable; MCP task creation will fail closed");
            None
        }
    };
    let step_journal = if crate::config::codemode_journal_enabled() {
        match labby_gateway::codemode_journal::StepJournalStore::open(
            crate::config::codemode_journal_db_path()?,
        )
        .await
        {
            Ok(store) => Some(Arc::new(store)),
            Err(error) => {
                health.record_degraded(
                    crate::runtime_health::CODEMODE_JOURNAL_UNAVAILABLE,
                    format!(
                        "Code Mode journaling is disabled because its store failed to open: {error}"
                    ),
                );
                tracing::warn!(
                    error = %error,
                    "failed to open Code Mode step journal; journaling disabled for this run"
                );
                None
            }
        }
    } else {
        None
    };
    let mut pool_builder =
        initial_gateway_pool(config, upstream_drain.clone()).with_usage_store(usage_store.clone());
    if let Some(store) = &task_route_store {
        pool_builder = pool_builder.with_task_route_store(Arc::clone(store));
    }
    if let Some(rt) = &upstream_oauth_runtime {
        pool_builder = pool_builder.with_oauth_client_cache(rt.cache.clone());
    }
    let pool = Arc::new(pool_builder);
    if !suppress_upstream_runtime {
        pool.seed_lazy_upstreams(&config.upstream).await;
        if aggregate_proxy {
            use futures::{StreamExt as _, TryStreamExt as _};
            // Cold package runners are independent; bound fanout while requiring
            // every configured server to finish before advertising the aggregate.
            futures::stream::iter(config.upstream.iter().map(|upstream| {
                let pool = pool.clone();
                async move {
                    pool.ensure_tools_for_upstream(upstream, None, None)
                        .await
                        .with_context(|| {
                            format!("proxy MCP upstream `{}` failed discovery", upstream.name)
                        })?;
                    let tools = pool.healthy_tools_for_upstream(&upstream.name).await;
                    anyhow::ensure!(!tools.is_empty(), "proxy MCP upstream `{}` did not expose tools", upstream.name);
                    for tool in tools {
                        anyhow::ensure!(!tool.tool.name.contains("::"),
                            "proxy MCP upstream `{}` exposes tool `{}` with unsupported namespace separator `::`", upstream.name, tool.tool.name);
                    }
                    anyhow::Ok(())
                }
            }))
            .buffer_unordered(4)
            .try_collect::<Vec<_>>()
            .await?;
        }
        tracing::info!(
            subsystem = "gateway_client",
            phase = "discovery.lazy",
            upstream_count = config.upstream.len(),
            seeded_upstream_count = pool.upstream_count().await,
            "upstream gateway discovery deferred until first use"
        );
        gateway_runtime.swap(Some(pool)).await;
    } else {
        tracing::info!(
            subsystem = "gateway_client",
            phase = "discovery.skipped",
            spawn_depth,
            "upstream discovery skipped because stdio recursion guard is active"
        );
    }
    let (notify_tx, notify_rx) = mpsc::unbounded_channel();
    let client_registry = notifier.client_registry.clone();
    let upstream_notifier = notifier.clone();
    let notification_runtime = gateway_runtime.clone();
    background_workers.launch(startup_effects, move |cancel| {
        upstream_notifier.run_upstream_notifications_with_cancel(notification_runtime, cancel)
    });
    let catalog_notifier = notifier.clone();
    background_workers.launch(startup_effects, move |cancel| {
        catalog_notifier.run_with_cancel(notify_rx, cancel)
    });
    let config_path = config_toml_path()?;
    let live_config = Arc::new(std::sync::RwLock::new(config.clone()));
    let store: Arc<dyn labby_gateway::gateway::config_store::GatewayConfigStore> = Arc::new(
        LabConfigStore::new(Arc::clone(&live_config), config_path.clone())
            .with_service_clients(SharedServiceClients::from_env()),
    );
    let registry: Arc<dyn labby_gateway::gateway::service_registry::GatewayServiceRegistry> =
        Arc::new(registry);
    let gateway_manager = GatewayManager::from_config(
        GatewayManagerConfig {
            config_path,
            store,
            registry,
            in_process_connector: Some(crate::composition::in_process_connector()),
            oauth: upstream_oauth_runtime.map(|rt| GatewayOauthConfig {
                managers: rt.managers,
                cache: rt.cache,
                sqlite: rt.sqlite,
                key: rt.key,
                redirect_uri: rt.redirect_uri,
            }),
            resource_registry,
            usage_store: usage_store.clone(),
            task_route_store: task_route_store.clone(),
            code_mode_app_state: notifier.code_mode_app_state.clone(),
            execution_capability_provider: Some(
                crate::dispatch::execution_catalog::CanonicalExecutionCatalogProvider::production()
                    .context("open canonical ExecutionLoadout catalogs")?,
            ),
        },
        gateway_runtime,
    )?;
    #[cfg(feature = "skills")]
    let gateway_manager = gateway_manager.with_code_mode_skill_provider(Arc::new(
        crate::skills::code_mode::CanonicalCodeModeSkillProvider,
    ));
    let gateway_manager = gateway_manager.with_code_mode_artifact_search_provider(Arc::new(
        crate::dispatch::code_mode_search::ProductCodeModeArtifactSearchProvider::production()?,
    ));
    let gateway_manager = gateway_manager.with_code_mode_personal_oauth_provider(Arc::new(
        crate::dispatch::code_mode_authority::CanonicalPersonalOauthProvider,
    ));
    // Labby's own services reach Code Mode under the `labby` namespace with
    // each request's own authority (see `mcp::codemode_native`).
    let gateway_manager = gateway_manager.with_code_mode_native_provider(Arc::new(
        crate::mcp::codemode_native::CanonicalNativeProvider,
    ));
    let gateway_manager = gateway_manager
        .with_personal_oauth_return_origins(auth_config.personal_oauth_return_origins.clone());

    // Code Mode `openapi` provider: config-parse errors DO fail boot (bad TOML),
    // but spec-LOAD failures never do — `OpenApiRegistry::load` degrades + WARNs
    // per spec. Build the hardened dispatch client + the registry (concurrent,
    // 8s per-spec timeout) and inject both into the gateway host.
    let openapi_provider_config =
        crate::config::load_openapi_provider_config(&config.openapi, &|k| std::env::var(k).ok())?;
    let openapi_http_client = labby_openapi::http::build_dispatch_client()?;
    let openapi_registry =
        labby_openapi::OpenApiRegistry::load(openapi_provider_config, Duration::from_secs(8)).await;
    if !openapi_registry.warnings().is_empty() {
        health.record_degraded(
            crate::runtime_health::OPENAPI_PROVIDER_DEGRADED,
            format!(
                "OpenAPI provider capability is partially unavailable: {}",
                openapi_registry.warnings().join("; ")
            ),
        );
    }
    if openapi_registry.is_empty() {
        tracing::info!(
            service = "openapi",
            "openapi code-mode provider: no specs configured/loaded"
        );
    } else {
        tracing::info!(
            service = "openapi",
            specs = ?openapi_registry.labels(),
            "openapi code-mode provider ready"
        );
    }
    let mut gateway_manager = gateway_manager
        .with_openapi(openapi_registry, openapi_http_client)
        .with_client_registry(client_registry);
    if integrated_trusted_host {
        let socket_path = std::env::var("LABBY_CORE_PROVIDER_SOCKET_PATH")
            .context("integrated trusted-host mode requires LABBY_CORE_PROVIDER_SOCKET_PATH")?;
        let provider = labby_gateway::core_provider::CoreProviderClient::new(socket_path)
            .map_err(|error| anyhow::anyhow!(error))?;
        gateway_manager = gateway_manager.with_core_provider_client(provider);
    }
    if let Some(store) = step_journal.clone() {
        gateway_manager = gateway_manager.with_step_journal(store);
    }

    // Replacement pools and Code Mode use the exact same runtime owners.
    // Owners alone decide when settlement is known.
    gateway_manager = gateway_manager.with_rolling_drain_sources(code_mode_drain, upstream_drain);
    gateway_manager.set_notifier(CatalogChangeNotifier::new(notify_tx));
    let gateway_manager = Arc::new(gateway_manager);
    // Seed config for both transports so MCP catalog visibility and code-mode
    // settings match the persisted config. Normal stdio follows the same gateway
    // runtime path as HTTP; only recursive stdio children suppress upstream
    // spawning.
    if defer_recovery {
        let prepared = gateway_manager
            .try_seed_config_deferred(config.to_gateway_config())
            .await
            .context("loaded gateway config failed validation")?;
        let manager = Arc::clone(&gateway_manager);
        startup_effects
            .run_or_hold(async move {
                if !manager.start_seeded_recovery(prepared).await {
                    tracing::warn!(
                        subsystem = "gateway_client",
                        "startup recovery publication was superseded; stale generation not armed"
                    );
                }
            })
            .await;
    } else {
        gateway_manager
            .try_seed_config(config.to_gateway_config())
            .await
            .context("loaded gateway config failed validation")?;
    }
    install_gateway_manager(Arc::clone(&gateway_manager));
    if !suppress_upstream_runtime {
        // A saved edit to config.toml or .env reloads this gateway, with no
        // SIGUSR1 needed. Recursive stdio children leave that to their parent.
        let manager = Arc::clone(&gateway_manager);
        let config_path = gateway_manager.config_path().to_path_buf();
        let watch_drain = background_drain.clone();
        background_workers.launch(startup_effects, move |cancel| {
            crate::config::watch::run_owned(manager, config_path, watch_drain, cancel)
        });
    }
    if !suppress_upstream_runtime {
        match config.gateway_import_mode {
            crate::config::GatewayImportMode::Off => {
                tracing::info!(
                    subsystem = "gateway_client",
                    phase = "auto_import.skipped",
                    reason = "gateway_import_mode=off",
                    "external MCP config auto-import disabled"
                );
            }
            crate::config::GatewayImportMode::Pending => {
                match gateway_manager.discover_into_pending().await {
                    Ok(result) => {
                        tracing::info!(
                            subsystem = "gateway_client",
                            phase = "auto_import.pending",
                            queued = result.queued,
                            skipped = result.skipped,
                            "discovered servers queued for approval"
                        );
                    }
                    Err(error) => {
                        health.record_degraded(
                            crate::runtime_health::GATEWAY_IMPORT_DEGRADED,
                            format!("pending gateway discovery failed during startup: {error}"),
                        );
                        tracing::warn!(
                            subsystem = "gateway_client",
                            phase = "auto_import.pending_failed",
                            error = %error,
                            "pending-mode discovery failed"
                        );
                    }
                }
            }
            crate::config::GatewayImportMode::Auto => {
                match gateway_manager.auto_import_discovered_configs().await {
                    Ok(result) => {
                        tracing::info!(
                            subsystem = "gateway_client",
                            phase = "auto_import.finish",
                            imported = result.imported.len(),
                            skipped = result.skipped.len(),
                            errors = result.errors.len(),
                            "external MCP configs auto-imported"
                        );
                    }
                    Err(error) => {
                        health.record_degraded(
                            crate::runtime_health::GATEWAY_IMPORT_DEGRADED,
                            format!("gateway auto-import failed during startup: {error}"),
                        );
                        tracing::warn!(
                            subsystem = "gateway_client",
                            phase = "auto_import.failed",
                            error = %error,
                            "external MCP config auto-import failed"
                        );
                    }
                }
            }
        }
        tracing::info!(
            subsystem = "gateway_client",
            phase = "manager.ready",
            transport = ?transport,
            upstream_count = gateway_manager.current_config().await.upstream.len(),
            "gateway manager installed"
        );
    } else {
        tracing::info!(
            subsystem = "gateway_client",
            phase = "manager.ready",
            transport = ?transport,
            spawn_depth,
            upstream_count = gateway_manager.current_config().await.upstream.len(),
            "gateway manager installed with upstream spawning suppressed"
        );
    }
    // Retention/cadence policy lives in `UsageStore::spawn_prune_loop`; this
    // is just configuration wiring for that one call.
    const USAGE_PRUNE_INTERVAL: Duration = Duration::from_hours(6);
    const USAGE_RETENTION_SECS: i64 = 30 * 24 * 60 * 60; // 30 days
    if let Some(store) = usage_store.clone() {
        let drain = background_drain.clone();
        background_workers.launch(startup_effects, move |cancel| {
            store.run_prune_loop_owned(USAGE_RETENTION_SECS, USAGE_PRUNE_INTERVAL, drain, cancel)
        });
    }
    // Retention/cadence policy for the durable Code Mode step journal; mirrors
    // the usage-store cadence above.
    const JOURNAL_PRUNE_INTERVAL: Duration = Duration::from_hours(6);
    const JOURNAL_RETENTION_SECS: i64 = 30 * 24 * 60 * 60; // 30 days
    if let Some(store) = step_journal.clone() {
        background_workers.launch(startup_effects, move |cancel| {
            store.run_prune_loop_owned(
                JOURNAL_RETENTION_SECS,
                JOURNAL_PRUNE_INTERVAL,
                background_drain,
                cancel,
            )
        });
    }
    Ok(gateway_manager)
}

#[cfg(not(feature = "gateway"))]
fn reject_protected_routes_without_gateway(
    config: &LabConfig,
    health: &crate::runtime_health::SubsystemHealth,
) -> Result<()> {
    if !config.protected_mcp_routes.is_empty() {
        anyhow::bail!(
            "protected MCP routes are configured but this labby build does not include the gateway feature"
        );
    }
    // Configured upstreams are harmless without the gateway client, but the
    // operator should know they're being ignored rather than silently dropped.
    if !config.upstream.is_empty() {
        health.record_degraded(
            crate::runtime_health::GATEWAY_FEATURE_UNAVAILABLE,
            format!(
                "{} gateway upstream(s) are configured but this Labby build does not include the gateway feature; those upstreams are unavailable. Install a gateway-enabled build or remove the unused upstream configuration.",
                config.upstream.len()
            ),
        );
        tracing::warn!(
            subsystem = "startup",
            phase = "bootstrap.plan",
            upstream_count = config.upstream.len(),
            "gateway upstreams are configured but this build has no gateway support (gateway feature); capability health reports them as unavailable"
        );
    }
    Ok(())
}

/// Run as a pure stdio<->streamable-HTTP bridge to an already-detected live
/// daemon. No `GatewayManager`, no upstream pool, no local OAuth state --
/// every request is forwarded to `live` and its response piped straight
/// back. See `crate::mcp::bridge` for what is and isn't forwarded.
#[cfg(feature = "gateway")]
async fn run_stdio_bridge(
    live: crate::live_gateway::LiveGateway,
    claude_channel: bool,
    agent_messages: bool,
    no_bundled_skills: bool,
    code_mode: &labby_runtime::gateway_config::CodeModeConfig,
) -> Result<ExitCode> {
    use crate::mcp::bridge::{BridgeClientHandler, BridgeServerHandler};

    let local_bridge = if claude_channel || agent_messages {
        let target =
            url::Url::parse(live.server_url()).context("invalid local notification daemon URL")?;
        let loopback = match target.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            // Literal loopback avoids DNS or proxy ambiguity.
            _ => false,
        };
        if !loopback {
            anyhow::bail!(
                "local push and messaging require a daemon at a literal loopback address using this Labby installation"
            );
        }
        let paths = crate::installation::InstallationPaths::resolve()?;
        let installation = crate::installation::identity::existing_installation_id(&paths)
            .context(
                "local push and messaging require the Labby installation used by the daemon",
            )?;
        let expected =
            crate::dispatch::codemode_notices::inbox_binding(paths.root(), &installation);
        // Acquire before connecting/opening the local durable store, so a
        // controller can defer before preparing an update for an active bridge.
        let lease = Arc::new(
            crate::installation::bridge_lock::BridgeLease::acquire(&paths)
                .context("local messaging bridge admission is unavailable")?,
        );
        Some((paths, expected, lease))
    } else {
        None
    };
    let client_handler = BridgeClientHandler::new();
    let service = live
        .connect_service_bounded(client_handler)
        .await
        .context("connect to live labby serve daemon for stdio bridging")?;
    let (channel, messages) = if let Some((paths, expected, lease)) = local_bridge {
        let peer = service.peer_info();
        let actual = peer
            .as_ref()
            .and_then(|info| info.meta.as_ref())
            .and_then(|meta| meta.get(crate::mcp::claude_channel::BRIDGE_BINDING_META))
            .and_then(serde_json::Value::as_str);
        if actual != Some(expected.as_str()) {
            anyhow::bail!(
                "could not verify that the daemon shares this Labby inbox; check LABBY_HOME, authentication, and the daemon version"
            );
        }

        let store = crate::dispatch::codemode_notices::NoticeStore::open_bridge_installation(lease)
            .await
            .context("open durable local inbox")?;
        let channel =
            claude_channel.then(|| crate::mcp::claude_channel::ChannelSession::new(store.clone()));
        let messages = if agent_messages {
            let key = crate::dispatch::agent_messages::proof::MessageKey::open_at(paths.root())
                .context("open private message installation key")?;
            let recipient =
                local_message_recipient(channel.as_deref(), || ulid::Ulid::new().to_string());
            Some(crate::mcp::session_messages::LocalMessageSession::bridge(
                store, key, expected, recipient, live,
            ).await.context("verify live daemon message authority; enable --agent-messages on the daemon and check authentication")?)
        } else {
            None
        };
        (channel, messages)
    } else {
        (None, None)
    };
    let handler = BridgeServerHandler::new(service)
        .with_local_messages(messages.clone())
        .with_stdio_channel(channel.clone(), code_mode.response_envelope_max_bytes())
        .with_hidden_bundled_skills(no_bundled_skills);
    let running = handler.serve(rmcp::transport::stdio_pipes()).await?;
    tracing::info!(
        subsystem = "startup",
        phase = "ready",
        transport = "stdio-bridge",
        "labby serve ready (bridging to live daemon)"
    );
    if let Some(messages) = messages {
        messages.wait(running, channel.as_deref()).await?;
    } else if let Some(channel) = channel {
        channel.wait(running).await?;
    } else {
        running.waiting().await?;
    }
    tracing::info!(
        subsystem = "startup",
        phase = "stop",
        transport = "stdio-bridge",
        "labby serve stdio bridge stopped"
    );
    Ok(ExitCode::SUCCESS)
}

#[cfg(feature = "gateway")]
fn local_message_recipient(
    channel: Option<&crate::mcp::claude_channel::ChannelSession>,
    session: impl FnOnce() -> String,
) -> crate::dispatch::codemode_notices::NoticeRecipient {
    use crate::dispatch::codemode_notices::{NoticeConsumer, NoticeRecipient};
    channel.map_or_else(
        || NoticeRecipient {
            actor: None,
            route: "root".into(),
            consumer: NoticeConsumer::Stdio { session: session() },
        },
        |channel| channel.recipient.clone(),
    )
}

#[cfg(feature = "gateway")]
struct StdioAgentOptions {
    claude_channel: bool,
    messages: bool,
}

fn run_stdio(
    registry: Arc<ToolRegistry>,
    #[cfg(feature = "gateway")] gateway_manager: Arc<GatewayManager>,
    access_runtime: Arc<AccessRuntime>,
    file_stash_runtime: Arc<crate::file_stash::FileStashRuntime>,
    // Durable installation identity this process resolved at startup. The
    // stdio route administers the same installation the HTTP route does.
    stdio_installation_id: Option<Arc<str>>,
    notifier: PeerNotifier,
    spawn_depth: Option<u32>,
    suppress_upstream_runtime: bool,
    recursion_guard_degrades_upstreams: bool,
    no_bundled_skills: bool,
    #[cfg(feature = "gateway")] agent_options: StdioAgentOptions,
) -> impl Future<Output = Result<ExitCode>> {
    // The server bootstrap stays on the stack throughout this session. Keep
    // the protocol future on the heap rather than copying it into that frame.
    Box::pin(async move {
        let file_stash_shutdown = Arc::clone(&file_stash_runtime);
        if recursion_guard_degrades_upstreams {
            tracing::warn!(
                surface = "mcp",
                service = "stdio",
                action = "recursion_guard.degraded",
                subsystem = "mcp_server",
                phase = "stdio.recursion_guard",
                transport = "stdio",
                spawn_depth,
                "nested stdio recursion guard disabled an expected upstream MCP runtime; capability health contains remediation"
            );
        } else if suppress_upstream_runtime {
            tracing::info!(
                surface = "mcp",
                service = "stdio",
                action = "recursion_guard.detected",
                subsystem = "mcp_server",
                phase = "stdio.recursion_guard",
                transport = "stdio",
                spawn_depth,
                "stdio recursion guard active; no configured or auto-import upstream runtime is expected, so no user-facing capability is degraded"
            );
        } else {
            tracing::info!(
                surface = "mcp",
                service = "stdio",
                action = "recursion_guard.clear",
                subsystem = "mcp_server",
                phase = "stdio.recursion_guard",
                transport = "stdio",
                spawn_depth,
                "stdio MCP recursion guard clear"
            );
        }
        tracing::info!(
            surface = "mcp",
            service = "stdio",
            action = "server.start",
            subsystem = "mcp_server",
            phase = "start",
            transport = "stdio",
            services = registry.services().len(),
            "starting stdio mcp server"
        );
        tracing::info!(
            subsystem = "startup",
            phase = "ready",
            transport = "stdio",
            services = registry.services().len(),
            "labby serve ready"
        );
        let service_count = registry.services().len();
        #[cfg(feature = "gateway")]
        let route_runtime = {
            let store =
                match crate::dispatch::codemode_notices::NoticeStore::open_installation().await {
                    Ok(store) => store,
                    Err(error) => {
                        tracing::error!(
                            subsystem = "agent_notifications",
                            kind = error.kind(),
                            "durable stdio agent inbox unavailable; no memory fallback"
                        );
                        crate::dispatch::codemode_notices::NoticeStore::disabled()
                    }
                };
            let mut runtime =
                crate::mcp::runtime::McpRouteRuntime::with_notification_store(store.clone());
            if agent_options.claude_channel {
                if !store.is_enabled() {
                    anyhow::bail!("--claude-channel requires the durable notification inbox");
                }
                runtime.claude_channel = Some(crate::mcp::claude_channel::ChannelSession::new(
                    store.clone(),
                ));
            }
            if agent_options.messages {
                let paths = crate::installation::InstallationPaths::resolve()?;
                let installation = stdio_installation_id
                    .as_deref()
                    .context("missing local installation identity")?;
                let binding =
                    crate::dispatch::codemode_notices::inbox_binding(paths.root(), installation);
                let key = crate::dispatch::agent_messages::proof::MessageKey::open_at(paths.root())
                    .context("open private message installation key")?;
                let recipient = local_message_recipient(runtime.claude_channel.as_deref(), || {
                    runtime.notification_stdio_session().to_owned()
                });
                runtime.local_messages = Some(
                    crate::mcp::session_messages::LocalMessageSession::standalone(
                        store, &key, &binding, recipient,
                    )
                    .context("initialize local message session")?,
                );
            }
            runtime.hide_bundled_skills = no_bundled_skills;
            Arc::new(runtime)
        };
        #[cfg(not(feature = "gateway"))]
        let route_runtime = {
            let mut runtime = crate::mcp::runtime::McpRouteRuntime::default();
            runtime.hide_bundled_skills = no_bundled_skills;
            Arc::new(runtime)
        };
        let server = LabMcpServer {
            installation_id: stdio_installation_id,
            registry,
            access_runtime,
            file_stash_runtime,
            #[cfg(feature = "gateway")]
            gateway_manager: Some(Arc::clone(&gateway_manager)),
            peers: Arc::clone(&notifier.peers),
            code_mode_app_state: notifier.code_mode_app_state.clone(),
            last_listed_tool_contract: Default::default(),
            route_runtime,
            #[cfg(feature = "gateway")]
            client_registry: notifier.client_registry.clone(),
            transport_label: "stdio",
            route_scope: crate::mcp::route_scope::McpRouteScope::Root,
            relay_session_id: crate::mcp::server::next_relay_session_id(),
            #[cfg(test)]
            code_mode_widget_callbacks_enabled_for_test: false,
        };
        #[cfg(feature = "gateway")]
        let channel = server.route_runtime.claude_channel.clone();
        #[cfg(feature = "gateway")]
        let messages = server.route_runtime.local_messages.clone();
        let serving = async {
            match server.serve(rmcp::transport::stdio_pipes()).await {
                Ok(running) => {
                    tracing::info!(
                        surface = "mcp",
                        service = "stdio",
                        action = "server.ready",
                        subsystem = "mcp_server",
                        phase = "ready",
                        transport = "stdio",
                        services = service_count,
                        "stdio mcp server ready"
                    );
                    #[cfg(feature = "gateway")]
                    {
                        if let Some(messages) = messages {
                            messages
                                .wait(running, channel.as_deref())
                                .await
                                .map_err(Into::into)
                        } else if let Some(channel) = channel {
                            channel.wait(running).await.map_err(Into::into)
                        } else {
                            running.waiting().await.map(|_| ()).map_err(Into::into)
                        }
                    }
                    #[cfg(not(feature = "gateway"))]
                    running.waiting().await.map(|_| ()).map_err(Into::into)
                }
                Err(error) => Err(error.into()),
            }
        };
        // Handling the signal also keeps one that a client sends after closing
        // the input from ending the process before its upstreams are stopped.
        #[cfg(unix)]
        let mut signal = std::pin::pin!(wait_for_shutdown_signal("stdio"));
        #[cfg(unix)]
        let (server_result, signalled): (Result<()>, bool) = tokio::select! {
            result = serving => (result, false),
            result = &mut signal => (result, true),
        };
        #[cfg(not(unix))]
        let server_result: Result<()> = serving.await;
        // A script may finish after its client closed the input, but no signal
        // waits for it.
        #[cfg(feature = "gateway")]
        finish_code_mode_runs(gateway_manager.shutdown_code_mode_runner_pool(), async {
            #[cfg(unix)]
            if !signalled {
                drop(signal.await);
            }
            #[cfg(not(unix))]
            std::future::pending::<()>().await;
        })
        .await;
        #[cfg(all(unix, not(feature = "gateway")))]
        let _ = signalled;
        file_stash_shutdown.shutdown().await;
        #[cfg(feature = "gateway")]
        gateway_manager.shutdown_upstream_pool().await;
        server_result?;
        tracing::info!(
            surface = "mcp",
            service = "stdio",
            action = "server.stop",
            subsystem = "mcp_server",
            phase = "stop",
            transport = "stdio",
            "stdio mcp server stopped"
        );
        Ok(ExitCode::SUCCESS)
    })
}

fn resolve_lab_spawn_depth(env: Option<String>) -> Option<u32> {
    env.as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse::<u32>().ok())
}

fn stdio_recursion_guard_active(stdio_mode: bool, spawn_depth: Option<u32>) -> bool {
    stdio_mode && spawn_depth.unwrap_or_default() > 0
}

#[cfg(feature = "gateway")]
fn stdio_guard_degrades_gateway(config: &LabConfig, suppress_upstream_runtime: bool) -> bool {
    suppress_upstream_runtime
        && (!config.upstream.is_empty()
            || !matches!(
                config.gateway_import_mode,
                crate::config::GatewayImportMode::Off
            ))
}

/// Build the MCP streamable HTTP service from app state.
///
/// The factory closure clones `Arc<ToolRegistry>` from `AppState` and constructs
/// a new `LabMcpServer`. Construction cost: two Arc increments.
///
/// **Per request, not per session.** This service is configured with
/// `NeverSessionManager` and `legacy_session_mode(false)`, so rmcp invokes the
/// factory on every POST rather than once per connection, and serves each one
/// over a `OneshotTransport` that ends with the response. There is no
/// connection-scoped `LabMcpServer` on this transport, and no `GET`/SSE stream
/// (rmcp routes `GET` only under `legacy_session_mode` or with an event store,
/// so it answers `405`). Cross-request continuity comes from the shared
/// `PeerNotifier` registry, not from the server instance.
///
/// Contrast `run_stdio`, where one instance does serve the whole process.
fn build_mcp_service(
    state: &AppState,
    mcp_config: &crate::config::McpPreferences,
    notifier: PeerNotifier,
) -> Result<StreamableHttpService<LabMcpServer, NeverSessionManager>> {
    // Admit the address this listener is bound to. Keep the additional host
    // scoped to root MCP, not protected upstream routes.
    let local_host: Vec<_> = state.listener_host.clone().into_iter().collect();
    build_mcp_service_with_scope(
        state,
        mcp_config,
        notifier,
        crate::mcp::route_scope::McpRouteScope::Root,
        &local_host,
    )
}

fn build_mcp_service_with_scope(
    state: &AppState,
    mcp_config: &crate::config::McpPreferences,
    notifier: PeerNotifier,
    route_scope: crate::mcp::route_scope::McpRouteScope,
    extra_allowed_hosts: &[String],
) -> Result<StreamableHttpService<LabMcpServer, NeverSessionManager>> {
    let registry = Arc::clone(&state.registry);
    let access_runtime = Arc::clone(&state.access_runtime);
    let file_stash_runtime = Arc::clone(&state.file_stash_runtime);
    // The MCP route serves the same installation this process bound for the
    // HTTP surface; both adapters must see one identity.
    let installation_id = state.installation_id.clone();
    #[cfg(feature = "gateway")]
    let gateway_manager = state.gateway_manager.clone();

    let session_manager = Arc::new(NeverSessionManager::default());

    let resource_url = state
        .auth_config
        .as_ref()
        .and_then(|cfg| cfg.public_url.as_ref().map(url::Url::as_str));
    let mut origin_hosts = allowed_hosts(mcp_config.allowed_hosts.as_deref().unwrap_or(&[]), None);
    let mut allowed_hosts = allowed_hosts(
        mcp_config.allowed_hosts.as_deref().unwrap_or(&[]),
        resource_url,
    );
    let mut seen_allowed_hosts: std::collections::HashSet<String> =
        allowed_hosts.iter().cloned().collect();
    for host in extra_allowed_hosts {
        if seen_allowed_hosts.insert(host.clone()) {
            allowed_hosts.push(host.clone());
        }
        if !origin_hosts.contains(host) {
            origin_hosts.push(host.clone());
        }
    }
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(allowed_hosts.clone())
        .with_allowed_origins(allowed_origins(
            &origin_hosts,
            mcp_config.port.unwrap_or(8765),
            resource_url,
        ))
        .with_legacy_session_mode(false)
        .with_json_response(true);
    tracing::info!(
        surface = "mcp",
        service = "labby",
        action = "server.init",
        subsystem = "mcp_server",
        phase = "http.mount",
        transport = "http",
        protocol_version = "2026-07-28",
        lifecycle = "stateless",
        allowed_host_count = allowed_hosts.len(),
        "http mcp service configured"
    );

    // All HTTP sessions share the same PeerNotifier (and thus the same peers
    // vec) so that gateway reload notifications reach every connected session.
    let shared_peers = Arc::clone(&notifier.peers);
    let shared_code_mode_app_state = notifier.code_mode_app_state.clone();
    #[cfg(feature = "gateway")]
    let shared_route_runtime = {
        let mut runtime = crate::mcp::runtime::McpRouteRuntime::with_notification_store(
            state.agent_notifications.clone(),
        );
        if route_scope.is_root() {
            runtime.agent_events = state.agent_events.clone();
            runtime.http_messages = state.agent_messages.clone();
            runtime.event_credential_adapter = state.access_credential_adapter.clone();
        }
        Arc::new(runtime)
    };
    #[cfg(not(feature = "gateway"))]
    let shared_route_runtime: Arc<crate::mcp::runtime::McpRouteRuntime> = Default::default();
    shared_route_runtime
        .configure_trust_forwarded_headers(state.config.api.trust_forwarded_headers);
    #[cfg(feature = "gateway")]
    let shared_client_registry = notifier.client_registry.clone();
    let route_scope_label = route_scope.label();

    Ok(StreamableHttpService::new(
        move || {
            let reg = Arc::clone(&registry);
            let access_runtime = Arc::clone(&access_runtime);
            let file_stash_runtime = Arc::clone(&file_stash_runtime);
            #[cfg(feature = "gateway")]
            let manager = gateway_manager.clone();
            #[cfg(feature = "gateway")]
            let gateway_manager_configured = manager.is_some();
            #[cfg(not(feature = "gateway"))]
            let gateway_manager_configured = false;
            let peers = Arc::clone(&shared_peers);
            let code_mode_app_state = shared_code_mode_app_state.clone();
            #[cfg(feature = "gateway")]
            let client_registry = shared_client_registry.clone();
            let route_scope = route_scope.clone();
            tracing::info!(
                surface = "mcp",
                service = "labby",
                action = "session.init",
                subsystem = "mcp_server",
                phase = "session.init",
                transport = "http",
                services = reg.services().len(),
                gateway_manager_configured,
                route_scope = %route_scope_label,
                "initializing HTTP MCP session handler"
            );
            Ok(LabMcpServer {
                installation_id: installation_id.clone(),
                registry: reg,
                access_runtime,
                file_stash_runtime,
                #[cfg(feature = "gateway")]
                gateway_manager: manager,
                peers,
                code_mode_app_state,
                // Stateless HTTP requests cannot prove that a listen belongs
                // to any earlier tools/list request. This per-request store is
                // therefore intentionally empty; listen catches up
                // conservatively instead of inheriting another conversation.
                last_listed_tool_contract: Default::default(),
                route_runtime: Arc::clone(&shared_route_runtime),
                #[cfg(feature = "gateway")]
                client_registry,
                transport_label: "http",
                route_scope,
                relay_session_id: crate::mcp::server::next_relay_session_id(),
                #[cfg(test)]
                code_mode_widget_callbacks_enabled_for_test: false,
            })
        },
        session_manager,
        config,
    ))
}

#[cfg(feature = "gateway")]
fn build_protected_mcp_routers(
    state: &AppState,
    mcp_config: &crate::config::McpPreferences,
    notifier: PeerNotifier,
) -> Result<Option<std::collections::HashMap<String, axum::Router>>> {
    let routes: Vec<_> = state
        .config
        .protected_mcp_routes
        .iter()
        .filter(|route| route.enabled && route.is_gateway_subset())
        .cloned()
        .collect();
    if routes.is_empty() {
        return Ok(None);
    }

    let mut routers = std::collections::HashMap::with_capacity(routes.len());
    for route in routes {
        let Some(scope) = crate::mcp::route_scope::McpRouteScope::from_protected_route(
            &route,
            &state.config.loadouts,
        )
        .map_err(anyhow::Error::msg)?
        else {
            continue;
        };
        let service = build_mcp_service_with_scope(
            state,
            mcp_config,
            notifier.clone(),
            scope.clone(),
            std::slice::from_ref(&route.public_host),
        )?;
        let router = with_files_relay_route(axum::Router::new(), &route.public_path, state, scope)
            .nest_service(&route.public_path, service)
            .layer(axum::middleware::from_fn(
                crate::mcp::origin_guard::reject_ambiguous_origin,
            ));
        routers.insert(route.name, router);
    }
    Ok(Some(routers))
}

/// Build the allowed hosts list for DNS rebinding protection.
///
/// Reads `LABBY_MCP_ALLOWED_HOSTS` (comma-separated) and the resolved resource
/// URL. Always includes loopback defaults. Rejects wildcard.
fn allowed_hosts(config_allowed_hosts: &[String], resource_url: Option<&str>) -> Vec<String> {
    let mut hosts = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
    for h in config_allowed_hosts.iter().map(String::as_str) {
        let h = h.trim();
        if h.is_empty() || h == "*" {
            continue;
        }
        if !hosts.contains(&h.to_string()) {
            hosts.push(h.to_string());
        }
    }
    if let Ok(extra) = std::env::var("LABBY_MCP_ALLOWED_HOSTS") {
        for h in extra.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            // Reject wildcard — would disable Host header validation entirely
            if h == "*" {
                tracing::warn!(
                    "ignoring wildcard '*' in LABBY_MCP_ALLOWED_HOSTS — \
                     would disable DNS rebinding protection"
                );
                continue;
            }
            if !hosts.contains(&h.to_string()) {
                hosts.push(h.to_string());
            }
        }
    }
    if let Some(url_str) = resource_url
        && let Ok(parsed) = url::Url::parse(url_str)
        && let Some(host) = parsed.host_str()
    {
        let h = host.to_string();
        if !hosts.contains(&h) {
            hosts.push(h);
        }
    }
    hosts
}

/// Build browser origins from the same authorities trusted by MCP Host validation.
///
/// An absent Origin remains valid for non-browser clients. A present Origin must
/// use HTTP(S) and name an explicitly allowed MCP authority.
fn allowed_origins(
    allowed_hosts: &[String],
    bound_port: u16,
    resource_url: Option<&str>,
) -> Vec<String> {
    let mut origins: Vec<String> = allowed_hosts
        .iter()
        .map(|host| {
            let authority = if host.parse::<std::net::Ipv6Addr>().is_ok() {
                format!("[{host}]:{bound_port}")
            } else if host
                .parse::<axum::http::uri::Authority>()
                .is_ok_and(|value| value.port_u16().is_some())
            {
                host.clone()
            } else {
                format!("{host}:{bound_port}")
            };
            format!("http://{authority}")
        })
        .collect();
    // rmcp lets an allowlist entry without a port match any port, so the
    // public resource origin is always written with its port.
    if let Some(origin) = resource_url
        .and_then(|value| url::Url::parse(value).ok())
        .and_then(|parsed| crate::mcp::origin_guard::explicit_port_origin(&parsed))
    {
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    origins
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use futures::StreamExt;
    use tower::ServiceExt;

    #[cfg(feature = "gateway")]
    use super::stdio_guard_degrades_gateway;
    use super::{
        McpArgs, PeerNotifier, ServeCommand, Transport, allowed_hosts, allowed_origins, bind_addr,
        build_http_router, filter_registry, initialize_selected_file_stash_runtime,
        is_loopback_host, resolve_lab_spawn_depth, resolve_port, resolve_transport,
        resolve_web_ui_auth_disabled, should_run_stdio, stdio_recursion_guard_active,
    };
    #[cfg(feature = "skills")]
    use super::{bootstrap_selected_skill_library_with, configure_skill_library_imports};
    use crate::api::AppState;
    use crate::cli::Cli;
    use crate::config::{LabConfig, McpPreferences, WebPreferences};
    use crate::registry::{build_default_registry, filter_built_in_upstream_apis};
    use clap::Parser;

    #[tokio::test]
    async fn excluding_stash_does_not_initialize_its_storage_root() {
        let registry = filter_registry(build_default_registry(), &["doctor".to_owned()])
            .expect("doctor is a registered service");
        let tempdir = tempfile::tempdir().expect("tempdir");
        let stash_root = tempdir.path().join("must-not-be-created");
        let mut config = LabConfig::default();
        config.file_stash.root = Some(stash_root.clone());

        let health = crate::runtime_health::SubsystemHealth::default();
        let runtime =
            initialize_selected_file_stash_runtime(&registry, &config, &health, false, None).await;

        assert!(!stash_root.exists());
        assert_eq!(health.degraded_codes(), Vec::<&str>::new());
        assert!(matches!(
            runtime.status().await,
            crate::file_stash::FileStashStatus::Blocked(_)
        ));
    }

    #[test]
    fn transport_resolution_prefers_explicit_stdio_then_cli_then_http_default() {
        let resolved = resolve_transport(
            Some(Transport::Http),
            Some(&ServeCommand::Mcp(McpArgs { stdio: true })),
            Some("http".into()),
            Some("http"),
        )
        .expect("mcp stdio command should win");
        assert!(matches!(resolved, Transport::Stdio));

        let resolved = resolve_transport(
            Some(Transport::Http),
            None,
            Some("stdio".into()),
            Some("stdio"),
        )
        .expect("cli value should win");
        assert!(matches!(resolved, Transport::Http));

        let resolved = resolve_transport(None, None, Some("http".into()), Some("stdio"))
            .expect("env value should win");
        assert!(matches!(resolved, Transport::Http));

        let resolved =
            resolve_transport(None, None, None, Some("stdio")).expect("config value should win");
        assert!(matches!(resolved, Transport::Stdio));

        let resolved =
            resolve_transport(None, None, None, None).expect("http should be the default");
        assert!(matches!(resolved, Transport::Http));

        let resolved = resolve_transport(
            Some(Transport::UnixSocket),
            None,
            Some("http".into()),
            Some("stdio"),
        )
        .expect("explicit Unix socket transport should win");
        assert!(matches!(resolved, Transport::UnixSocket));

        let resolved = resolve_transport(None, None, Some("unix_socket".into()), None)
            .expect("Unix socket env value should parse");
        assert!(matches!(resolved, Transport::UnixSocket));
        assert!(!should_run_stdio(Transport::UnixSocket, None));
    }

    #[test]
    fn port_resolution_prefers_cli_then_env_then_config() {
        assert_eq!(
            resolve_port(Some(9999), Some("8888".into()), Some(7777)).unwrap(),
            9999
        );
        assert_eq!(
            resolve_port(None, Some("8888".into()), Some(7777)).unwrap(),
            8888
        );
        assert_eq!(resolve_port(None, None, Some(7777)).unwrap(), 7777);
        assert_eq!(resolve_port(None, None, None).unwrap(), 8765);
    }

    #[test]
    fn services_allowlist_does_not_reenable_globally_disabled_upstreams() {
        let reg = filter_built_in_upstream_apis(build_default_registry(), false);
        let error = filter_registry(reg, &["gateway-alpha".to_string()])
            .expect_err("disabled gateway_alpha should be unknown to --services");
        assert!(error.to_string().contains("unknown service"));
    }

    #[cfg(feature = "skills")]
    #[test]
    fn excluded_artifacts_service_does_not_run_skill_library_bootstrap() {
        let registry = filter_registry(build_default_registry(), &["doctor".to_owned()]).unwrap();
        let health = crate::runtime_health::SubsystemHealth::default();
        let result =
            bootstrap_selected_skill_library_with(&registry, &health, || -> anyhow::Result<()> {
                panic!("excluded artifacts service must not touch Artifact Library storage")
            });
        assert!(result.is_none());
        assert_eq!(health.degraded_codes(), Vec::<&str>::new());
    }

    #[cfg(feature = "skills")]
    #[test]
    fn selected_artifact_service_degrades_when_skill_library_bootstrap_fails() {
        let registry =
            filter_registry(build_default_registry(), &["artifacts".to_owned()]).unwrap();
        let health = crate::runtime_health::SubsystemHealth::default();
        let result =
            bootstrap_selected_skill_library_with(&registry, &health, || -> anyhow::Result<u8> {
                anyhow::bail!("corrupt persisted Skill Library fixture")
            });
        assert!(result.is_none());
        assert_eq!(
            health.degraded_codes(),
            [crate::runtime_health::ARTIFACTS_UNAVAILABLE]
        );
    }

    /// Regression: production logged only the outer anyhow context
    /// ("configure Skill Library exact-source adapters") and hid the cause.
    #[cfg(feature = "skills")]
    #[test]
    fn skill_library_degradation_records_the_inner_cause() {
        use anyhow::Context as _;

        let registry =
            filter_registry(build_default_registry(), &["artifacts".to_owned()]).unwrap();
        let health = crate::runtime_health::SubsystemHealth::default();
        let result =
            bootstrap_selected_skill_library_with(&registry, &health, || -> anyhow::Result<u8> {
                Err(anyhow::anyhow!(
                    "Artifact authority pin must be a public address"
                ))
                .context("configure Skill Library exact-source adapters")
            });
        assert!(result.is_none());
        let details = health.degraded_details();
        assert_eq!(details.len(), 1);
        assert_eq!(
            details[0].1,
            "configure Skill Library exact-source adapters: \
             Artifact authority pin must be a public address"
        );
    }

    #[cfg(feature = "skills")]
    #[test]
    fn invalid_import_source_isolated_before_runtime_publication() {
        use crate::config::{ArtifactPreferences, ArtifactSourceConfig, ArtifactSourceKind};

        let root = tempfile::tempdir().unwrap();
        let mut config = LabConfig {
            artifacts: ArtifactPreferences {
                sources: vec![ArtifactSourceConfig {
                    id: "team-repo".to_owned(),
                    kind: ArtifactSourceKind::Repository,
                    endpoint: "not a url".to_owned(),
                    control_plane_url: None,
                    pinned_addresses: Vec::new(),
                    bearer_token_env: None,
                }],
                ..ArtifactPreferences::default()
            },
            ..LabConfig::default()
        };
        let sources = crate::dispatch::artifact_sources::admit_host_sources(&config);
        assert!(configure_skill_library_imports(&sources, root.path()).is_ok());

        config.artifacts = ArtifactPreferences::default();
        let sources = crate::dispatch::artifact_sources::admit_host_sources(&config);
        assert!(configure_skill_library_imports(&sources, root.path()).is_ok());
    }

    #[test]
    fn config_defaults_are_available_for_serve_resolution() {
        let cfg = LabConfig {
            mcp: McpPreferences {
                transport: Some("stdio".into()),
                host: Some("0.0.0.0".into()),
                port: Some(9000),
                allowed_hosts: Some(vec!["lab.internal".into()]),
                show_all: None,
                catalog_notification_timeout_ms: None,
                ..McpPreferences::default()
            },
            ..LabConfig::default()
        };
        assert_eq!(cfg.mcp.host.as_deref(), Some("0.0.0.0"));
    }

    #[test]
    fn web_ui_auth_disabled_resolution_prefers_config_then_default() {
        assert!(
            resolve_web_ui_auth_disabled(
                &WebPreferences {
                    assets_dir: None,
                    disable_auth: Some(true),
                },
                false,
                false
            )
            .unwrap()
        );
        assert!(!resolve_web_ui_auth_disabled(&WebPreferences::default(), true, false).unwrap());
        assert!(!resolve_web_ui_auth_disabled(&WebPreferences::default(), true, true).unwrap());
        assert!(!resolve_web_ui_auth_disabled(&WebPreferences::default(), false, false).unwrap());
    }

    #[test]
    fn serve_subcommand_parses_stdio_helper() {
        let cli = Cli::try_parse_from(["lab", "serve", "mcp", "--stdio"])
            .expect("nested stdio helper should parse");

        match cli.command {
            crate::cli::Command::Serve(args) => {
                assert!(args.transport.is_none());
                match args.command {
                    Some(ServeCommand::Mcp(McpArgs { stdio })) => assert!(stdio),
                    other => panic!("unexpected serve subcommand: {other:?}"),
                }
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn stdio_mode_is_selected_from_resolved_transport() {
        assert!(should_run_stdio(Transport::Stdio, None));
        assert!(should_run_stdio(
            Transport::Http,
            Some(&ServeCommand::Mcp(McpArgs { stdio: true })),
        ));
        assert!(!should_run_stdio(Transport::Http, None));
    }

    #[test]
    fn lab_spawn_depth_resolution_tolerates_bad_env() {
        assert_eq!(resolve_lab_spawn_depth(Some("2".into())), Some(2));
        assert_eq!(resolve_lab_spawn_depth(Some(" 3 ".into())), Some(3));
        assert_eq!(resolve_lab_spawn_depth(Some(String::new())), None);
        assert_eq!(resolve_lab_spawn_depth(Some("not-a-number".into())), None);
        assert_eq!(resolve_lab_spawn_depth(None), None);
    }

    #[test]
    fn stdio_recursion_guard_only_suppresses_child_spawns() {
        assert!(!stdio_recursion_guard_active(false, Some(2)));
        assert!(!stdio_recursion_guard_active(true, None));
        assert!(!stdio_recursion_guard_active(true, Some(0)));
        assert!(stdio_recursion_guard_active(true, Some(1)));
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn stdio_recursion_guard_warns_only_when_upstream_capability_is_expected() {
        let mut config = LabConfig::default();
        assert!(!stdio_guard_degrades_gateway(&config, false));
        assert!(!stdio_guard_degrades_gateway(&config, true));

        config.upstream.push(crate::config::UpstreamConfig {
            secret_env: Default::default(),
            name: "fixture".into(),
            display_name: None,
            lifecycle: None,
            enabled: true,
            priority: 1.0,
            url: None,
            transport: None,
            socket_path: None,
            headers: Default::default(),
            headers_env: Default::default(),
            agent_host_url: None,
            bearer_token_env: None,
            command: None,
            args: vec![],
            env: Default::default(),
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
            oauth: None,
            imported_from: None,
        });
        assert!(stdio_guard_degrades_gateway(&config, true));
        config.upstream.clear();

        config.gateway_import_mode = crate::config::GatewayImportMode::Pending;
        assert!(stdio_guard_degrades_gateway(&config, true));
    }

    #[test]
    fn loopback_host_detection() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("localhost"));
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(!is_loopback_host("192.168.1.100"));
        assert!(!is_loopback_host("lab.example.com"));
    }

    #[test]
    fn bind_addr_brackets_bare_ipv6_hosts() {
        assert_eq!(bind_addr("::1", 8765), "[::1]:8765");
        assert_eq!(bind_addr("[::1]", 8765), "[::1]:8765");
        assert_eq!(bind_addr("127.0.0.1", 8765), "127.0.0.1:8765");
    }

    #[test]
    fn allowed_hosts_include_resource_url_host() {
        let hosts = allowed_hosts(&[], Some("https://lab.example.com/mcp"));
        assert!(hosts.contains(&"lab.example.com".to_string()));
    }

    #[test]
    fn allowed_hosts_include_configured_hosts() {
        let hosts = allowed_hosts(&["lab.internal".to_string()], None);
        assert!(hosts.contains(&"lab.internal".to_string()));
    }

    #[test]
    fn allowed_origins_are_derived_from_trusted_mcp_hosts() {
        let origins = allowed_origins(
            &[
                "127.0.0.1".to_string(),
                "::1".to_string(),
                "lab.internal:9443".to_string(),
            ],
            8765,
            Some("https://public.example/mcp"),
        );
        assert!(origins.contains(&"http://127.0.0.1:8765".to_string()));
        assert!(origins.contains(&"http://[::1]:8765".to_string()));
        assert!(origins.contains(&"http://lab.internal:9443".to_string()));
        assert!(origins.contains(&"https://public.example:443".to_string()));
        assert!(!origins.contains(&"https://public.example".to_string()));
        assert!(!origins.contains(&"http://public.example".to_string()));
        assert!(!origins.contains(&"http://public.example:8765".to_string()));
    }

    /// Labby's public URL becomes an Origin entry with an explicit default
    /// port, and the Origin guard rejects repeated or malformed Origin values
    /// before rmcp. Together they must admit only the scheme default port.
    #[tokio::test]
    async fn public_origin_matches_only_the_default_port() {
        use rmcp::transport::streamable_http_server::{
            StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
        };

        #[derive(Clone)]
        struct Probe;
        impl rmcp::ServerHandler for Probe {}

        let origins = allowed_origins(&[], 8765, Some("https://lab.example.com/mcp"));
        assert!(origins.contains(&"https://lab.example.com:443".to_string()));
        let config = StreamableHttpServerConfig::default()
            .with_allowed_hosts(vec!["lab.example.com".to_string()])
            .with_allowed_origins(origins)
            .with_legacy_session_mode(false)
            .with_json_response(true);
        let service = StreamableHttpService::new(
            || Ok(Probe),
            std::sync::Arc::new(NeverSessionManager::default()),
            config,
        );
        let service =
            axum::Router::new()
                .nest_service("/mcp", service)
                .layer(axum::middleware::from_fn(
                    crate::mcp::origin_guard::reject_ambiguous_origin,
                ));
        for (origins, forbidden) in [
            (&["https://lab.example.com"][..], false),
            (&["https://lab.example.com:"][..], false),
            (&["https://lab.example.com:443"][..], false),
            (&["https://lab.example.com:8443"][..], true),
            // An unparseable port must not collapse to the default port.
            (&["https://lab.example.com:65536"][..], true),
            (&["https://lab.example.com:65979"][..], true),
            (&["http://lab.example.com"][..], true),
            (&["https://lab.example.com/mcp"][..], true),
            (&["https://attacker@lab.example.com"][..], true),
            (
                &["https://lab.example.com", "https://lab.example.com"][..],
                true,
            ),
            (
                &["https://lab.example.com", "https://evil.example"][..],
                true,
            ),
        ] {
            let mut request = Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "lab.example.com")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream");
            for origin in origins {
                request = request.header("origin", *origin);
            }
            let response = service
                .clone()
                .oneshot(
                    request
                        .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status() == StatusCode::FORBIDDEN,
                forbidden,
                "Origin {origins:?} returned {}",
                response.status()
            );
        }
    }

    #[tokio::test]
    async fn listener_host_is_admitted_without_other_hosts() {
        for (listener_host, accepted) in [
            ("192.0.2.42", "192.0.2.42:9123"),
            ("192.0.2.42", "192.0.2.42"),
            ("192.0.2.42", "192.0.2.42:80"),
            ("[2001:db8::42]", "[2001:db8::42]:9123"),
        ] {
            let state = AppState::new().with_listener_host(listener_host);
            let service = super::build_mcp_service(
                &state,
                &McpPreferences::default(),
                PeerNotifier::default(),
            )
            .unwrap();
            for (host, expected) in [
                (accepted, StatusCode::OK),
                ("192.0.2.43:9123", StatusCode::FORBIDDEN),
                ("unrelated.example:9123", StatusCode::FORBIDDEN),
            ] {
                let response = service.clone().oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("host", host)
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"listener-host-test","version":"1"}}}"#))
                    .unwrap()
            ).await.unwrap();
                assert_eq!(response.status(), expected, "Host {host}");
            }
        }
    }

    #[tokio::test]
    async fn hosted_http_without_http_mcp_keeps_v1_routes_but_not_mcp() {
        let state = AppState::new();
        let app = build_http_router(
            state,
            None,
            None,
            &McpPreferences::default(),
            &[],
            PeerNotifier::default(),
            false,
            false,
        )
        .expect("router without http mcp");

        let v1_response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/v1/setup/actions")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(v1_response.status(), StatusCode::OK);

        let mcp_response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/mcp")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(mcp_response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn hosted_http_with_http_mcp_mounts_mcp_route() {
        let state = AppState::new();
        let app = build_http_router(
            state,
            None,
            None,
            &McpPreferences::default(),
            &[],
            PeerNotifier::default(),
            true,
            false,
        )
        .expect("router with http mcp");

        let response = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/mcp")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_ne!(response.status(), StatusCode::NOT_FOUND);
    }

    /// The production router refuses the Origin forms only the ambiguous-Origin
    /// guard catches: an allowed origin sent twice, and one that carries a path.
    async fn assert_origin_guard_installed(
        app: &axum::Router,
        path: &str,
        host: &str,
        allowed_origin: &str,
    ) {
        let with_path = format!("{allowed_origin}{path}");
        for (origins, reason) in [
            (
                vec![allowed_origin, allowed_origin],
                "Multiple Origin headers",
            ),
            (vec![with_path.as_str()], "Invalid Origin header"),
        ] {
            let mut request = Request::builder()
                .method("POST")
                .uri(path)
                .header("host", host);
            for origin in &origins {
                request = request.header("origin", *origin);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origins:?}");
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("response body");
            assert!(
                String::from_utf8_lossy(&body).contains(reason),
                "{origins:?}: the guard, not the allowlist, refused it: {body:?}"
            );
        }
    }

    #[tokio::test]
    async fn http_mcp_validates_present_origin_and_allows_absence() {
        let app = build_http_router(
            AppState::new(),
            None,
            None,
            &McpPreferences::default(),
            &[],
            PeerNotifier::default(),
            true,
            false,
        )
        .expect("router with HTTP MCP");

        let invalid = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("host", "127.0.0.1:8765")
                    .header("origin", "https://attacker.invalid")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(invalid.status(), StatusCode::FORBIDDEN);
        assert_origin_guard_installed(&app, "/mcp", "127.0.0.1:8765", "http://127.0.0.1:8765")
            .await;

        for origin in [Some("http://127.0.0.1:8765"), None] {
            let mut request = Request::builder()
                .method("GET")
                .uri("/mcp")
                .header("host", "127.0.0.1:8765");
            if let Some(origin) = origin {
                request = request.header("origin", origin);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).expect("request"))
                .await
                .expect("response");
            assert_ne!(response.status(), StatusCode::FORBIDDEN);
        }
    }

    #[tokio::test]
    async fn http_mcp_adapts_every_declared_legacy_initialize_version() {
        let app = build_http_router(
            AppState::new(),
            None,
            None,
            &McpPreferences::default(),
            &[],
            PeerNotifier::default(),
            true,
            false,
        )
        .expect("router with HTTP MCP");
        for version in ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/mcp")
                        .header("host", "localhost")
                        .header("content-type", "application/json")
                        .header("accept", "application/json, text/event-stream")
                        .body(Body::from(
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "method": "initialize",
                                "params": {
                                    "protocolVersion": version,
                                    "capabilities": {},
                                    "clientInfo": {"name": "legacy-test", "version": "1.0"}
                                }
                            })
                            .to_string(),
                        ))
                        .expect("request"),
                )
                .await
                .expect("response");

            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("response body");
            let body: serde_json::Value =
                serde_json::from_slice(&body).expect("legacy initialize response is JSON-RPC");
            assert!(body.get("error").is_none(), "version {version}: {body}");
            assert_eq!(body["result"]["protocolVersion"], version);
            // Stateless HTTP has no session to push a legacy change notice
            // on, so `listChanged` is withheld instead of promised.
            assert!(
                body["result"]["capabilities"]["tools"]
                    .get("listChanged")
                    .is_none_or(|flag| flag == false),
                "version {version}: {body}"
            );
        }
    }

    #[tokio::test]
    async fn stateless_http_list_mutation_listen_race_catches_up_conservatively() {
        let notifier = PeerNotifier::default();
        let code_mode_app_state = notifier.code_mode_app_state.clone();
        let app = build_http_router(
            AppState::new(),
            None,
            None,
            &McpPreferences::default(),
            &[],
            notifier,
            true,
            false,
        )
        .expect("router with HTTP MCP");
        let meta = serde_json::json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": {
                "name": "stateless-baseline-test",
                "version": "1.0"
            },
            "io.modelcontextprotocol/clientCapabilities": {}
        });

        let listed = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2026-07-28")
                    .header("mcp-method", "tools/list")
                    .body(Body::from(
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "method": "tools/list",
                            "params": {"_meta": meta.clone()}
                        })
                        .to_string(),
                    ))
                    .expect("tools/list request"),
            )
            .await
            .expect("tools/list response");
        assert_eq!(listed.status(), StatusCode::OK);

        // Mutate the advertised contract after the caller's completed list and
        // before its separate stateless listen request. Sampling the live
        // contract during listen would incorrectly treat this new state as the
        // caller's baseline and suppress the required catch-up signal.
        code_mode_app_state.set_enabled(false);

        let listening = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2026-07-28")
                    .header("mcp-method", "subscriptions/listen")
                    .body(Body::from(
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": 2,
                            "method": "subscriptions/listen",
                            "params": {
                                "_meta": meta,
                                "notifications": {"toolsListChanged": true}
                            }
                        })
                        .to_string(),
                    ))
                    .expect("subscriptions/listen request"),
            )
            .await
            .expect("subscriptions/listen response");
        assert_eq!(listening.status(), StatusCode::OK);
        let mut stream = listening.into_body().into_data_stream();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut observed = Vec::new();
        while tokio::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, stream.next()).await {
                Ok(Some(chunk)) => {
                    observed.extend_from_slice(&chunk.expect("SSE chunk"));
                    if String::from_utf8_lossy(&observed)
                        .contains("notifications/tools/list_changed")
                    {
                        break;
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
        let observed = String::from_utf8_lossy(&observed);
        assert!(
            observed.contains("notifications/tools/list_changed"),
            "the list(A) -> mutate(B) -> listen race missed its conservative catch-up: {observed}"
        );
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn a_stopping_server_ends_open_and_new_subscriptions() {
        let notifier = PeerNotifier::default();
        let peers = std::sync::Arc::clone(&notifier.peers);
        let app = build_http_router(
            AppState::new(),
            None,
            None,
            &McpPreferences::default(),
            &[],
            notifier,
            true,
            false,
        )
        .expect("router with HTTP MCP");
        let listen = || {
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2026-07-28")
                .header("mcp-method", "subscriptions/listen")
                .body(Body::from(
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "subscriptions/listen",
                        "params": {
                            "_meta": {
                                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                                "io.modelcontextprotocol/clientInfo": {"name": "stop-test", "version": "1.0"},
                                "io.modelcontextprotocol/clientCapabilities": {}
                            },
                            "notifications": {"toolsListChanged": true}
                        }
                    })
                    .to_string(),
                ))
                .expect("subscriptions/listen request")
        };
        let end = |response: axum::response::Response| async move {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                axum::body::to_bytes(response.into_body(), usize::MAX),
            )
            .await
        };

        let open = app.clone().oneshot(listen()).await.expect("response");
        assert_eq!(open.status(), StatusCode::OK);
        let open = tokio::spawn(end(open));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!open.is_finished(), "a subscription stays open by itself");

        peers.stopping.cancel();
        open.await
            .expect("reader")
            .expect("the open stream ended")
            .expect("it ended cleanly");
        let late = app.oneshot(listen()).await.expect("response");
        end(late)
            .await
            .expect("a stream opened while stopping ends too")
            .expect("it ended cleanly");
        assert!(peers.read().await.is_empty());
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn stateless_http_fresh_tools_list_observes_code_mode_app_state_changes() {
        async fn listed_tool_names(app: axum::Router) -> Vec<String> {
            let response = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/mcp")
                        .header("host", "localhost")
                        .header("content-type", "application/json")
                        .header("accept", "application/json, text/event-stream")
                        .header("mcp-protocol-version", "2026-07-28")
                        .header("mcp-method", "tools/list")
                        .body(Body::from(
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "method": "tools/list",
                                "params": {
                                    "_meta": {
                                        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                                        "io.modelcontextprotocol/clientInfo": {
                                            "name": "stateless-app-state-test",
                                            "version": "1.0"
                                        },
                                        "io.modelcontextprotocol/clientCapabilities": {}
                                    }
                                }
                            })
                            .to_string(),
                        ))
                        .expect("tools/list request"),
                )
                .await
                .expect("tools/list response");
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("tools/list response body");
            let body: serde_json::Value =
                serde_json::from_slice(&body).expect("tools/list response is JSON-RPC");
            body["result"]["tools"]
                .as_array()
                .expect("tools array")
                .iter()
                .map(|tool| tool["name"].as_str().expect("tool name").to_string())
                .collect()
        }

        let tempdir = tempfile::tempdir().expect("tempdir");
        let manager = std::sync::Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                tempdir.path().join("gateway.toml"),
                crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
            ),
        );
        manager
            .seed_config_unchecked_for_tests(
                LabConfig {
                    code_mode: crate::config::CodeModeConfig {
                        enabled: true,
                        mcp_ui_enabled: false,
                        ..crate::config::CodeModeConfig::default()
                    },
                    ..LabConfig::default()
                }
                .to_gateway_config(),
            )
            .await;
        let state = AppState::new().with_gateway_manager(std::sync::Arc::clone(&manager));

        // Start with the inspector explicitly disabled for this transition test.
        // A manager-backed server reads the published config rather than the
        // mirrored session atomic, so the config is what a fresh listing must
        // observe.
        let notifier = PeerNotifier::default();
        let app = build_http_router(
            state,
            None,
            None,
            &McpPreferences::default(),
            &[],
            notifier.clone(),
            true,
            false,
        )
        .expect("router with HTTP MCP");

        let disabled = listed_tool_names(app.clone()).await;
        assert!(disabled.iter().any(|name| name == "codemode"));
        assert!(disabled.iter().any(|name| name == "mcp_app"));
        assert!(!disabled.iter().any(|name| name == "codemode_ui"));

        // A stateless HTTP server rebuilds per request, so the next listing
        // must observe the change rather than serve a cached catalog.
        manager
            .seed_config_unchecked_for_tests(
                LabConfig {
                    code_mode: crate::config::CodeModeConfig {
                        enabled: true,
                        mcp_ui_enabled: true,
                        ..crate::config::CodeModeConfig::default()
                    },
                    ..LabConfig::default()
                }
                .to_gateway_config(),
            )
            .await;
        let enabled = listed_tool_names(app).await;
        assert!(enabled.iter().any(|name| name == "codemode_ui"));
    }

    #[tokio::test]
    async fn http_mcp_discovers_all_supported_protocols() {
        let app = build_http_router(
            AppState::new(),
            None,
            None,
            &McpPreferences::default(),
            &[],
            PeerNotifier::default(),
            true,
            false,
        )
        .expect("router with HTTP MCP");
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2026-07-28")
                    .header("mcp-method", "server/discover")
                    .body(Body::from(
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "method": "server/discover",
                            "params": {
                                "_meta": {
                                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                                    "io.modelcontextprotocol/clientInfo": {
                                        "name": "stateless-test",
                                        "version": "1.0"
                                    },
                                    "io.modelcontextprotocol/clientCapabilities": {}
                                }
                            }
                        })
                        .to_string(),
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");

        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get("mcp-session-id").is_none());
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("response body");
        let body = String::from_utf8(body.to_vec()).expect("UTF-8 response");
        for version in rmcp::model::ProtocolVersion::KNOWN_VERSIONS {
            assert!(body.contains(version.as_str()), "missing {version}: {body}");
        }
        assert!(body.contains("\"resultType\":\"complete\""));
    }

    #[tokio::test]
    async fn http_mcp_rejects_mismatched_sep_2243_method_header() {
        let app = build_http_router(
            AppState::new(),
            None,
            None,
            &McpPreferences::default(),
            &[],
            PeerNotifier::default(),
            true,
            false,
        )
        .expect("router with HTTP MCP");
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2026-07-28")
                    .header("mcp-method", "resources/list")
                    .body(Body::from(
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "method": "tools/list",
                            "params": {
                                "_meta": {
                                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                                    "io.modelcontextprotocol/clientInfo": {
                                        "name": "header-test",
                                        "version": "1.0"
                                    },
                                    "io.modelcontextprotocol/clientCapabilities": {}
                                }
                            }
                        })
                        .to_string(),
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("response body");
        let body: serde_json::Value =
            serde_json::from_slice(&body).expect("header rejection is JSON-RPC");
        assert_eq!(body["error"]["code"], -32020);
    }

    #[tokio::test]
    async fn http_mcp_rejects_missing_sep_2243_name_header_for_tool_call() {
        let app = build_http_router(
            AppState::new(),
            None,
            None,
            &McpPreferences::default(),
            &[],
            PeerNotifier::default(),
            true,
            false,
        )
        .expect("router with HTTP MCP");
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("host", "localhost")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2026-07-28")
                    .header("mcp-method", "tools/call")
                    .body(Body::from(
                        serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "method": "tools/call",
                            "params": {
                                "name": "setup",
                                "arguments": {
                                    "action": "help",
                                    "params": {}
                                },
                                "_meta": {
                                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                                    "io.modelcontextprotocol/clientInfo": {
                                        "name": "header-test",
                                        "version": "1.0"
                                    },
                                    "io.modelcontextprotocol/clientCapabilities": {}
                                }
                            }
                        })
                        .to_string(),
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("response body");
        let body: serde_json::Value =
            serde_json::from_slice(&body).expect("header rejection is JSON-RPC");
        assert_eq!(body["error"]["code"], -32020);
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn protected_gateway_subset_builder_mounts_scoped_mcp_service() {
        let tempdir = tempfile::tempdir().expect("tempdir");
        let manager = std::sync::Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                tempdir.path().join("gateway.toml"),
                crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
            ),
        );
        let config = LabConfig {
            protected_mcp_routes: vec![crate::config::ProtectedMcpRouteConfig {
                name: "ops".to_string(),
                enabled: true,
                public_host: "mcp.example.com".to_string(),
                public_path: "/ops".to_string(),
                upstream: None,
                backend_url: String::new(),
                backend_mcp_path: "/mcp".to_string(),
                scopes: vec!["mcp:ops".to_string()],
                health_path: None,
                target: Some(crate::config::ProtectedMcpRouteTarget::GatewaySubset(
                    crate::config::ProtectedGatewaySubsetTarget {
                        project_id: None,
                        upstreams: vec!["gateway-alpha".to_string()],
                        services: vec!["gateway".to_string()],
                        expose_code_mode: false,
                        loadout: None,
                    },
                )),
            }],
            ..LabConfig::default()
        };
        manager.seed_config(config.to_gateway_config()).await;
        let state = AppState::new()
            .with_config(config)
            .with_gateway_manager(manager);
        let routers = super::build_protected_mcp_routers(
            &state,
            &McpPreferences::default(),
            PeerNotifier::default(),
        )
        .expect("protected mcp router")
        .expect("gateway subset router");
        let router = routers.get("ops").expect("ops scoped router").clone();
        assert_origin_guard_installed(
            &router,
            "/ops",
            "mcp.example.com",
            "https://mcp.example.com",
        )
        .await;

        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ops")
                    .header("host", "mcp.example.com")
                    .header("content-type", "application/json")
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2026-07-28")
                    .header("mcp-method", "server/discover")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","method":"server/discover","id":1,"params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"route-test","version":"1.0.0"},"io.modelcontextprotocol/clientCapabilities":{}}}}"#,
                    ))
                    .expect("request"),
            )
            .await
            .expect("response");

        assert_eq!(response.status(), StatusCode::OK);
    }

    /// `PUT` exists on a protected route only for relayed uploads.
    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn a_protected_route_takes_put_only_for_the_files_relay() {
        let tempdir = tempfile::tempdir().expect("tempdir");
        let manager = std::sync::Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                tempdir.path().join("gateway.toml"),
                crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
            ),
        );
        let config = LabConfig {
            protected_mcp_routes: vec![
                serde_json::from_value(serde_json::json!({
                    "name": "ops",
                    "enabled": true,
                    "public_host": "mcp.example.com",
                    "public_path": "/ops",
                    "target": {"kind": "gateway_subset", "upstreams": ["files"]},
                }))
                .expect("route"),
            ],
            ..LabConfig::default()
        };
        manager
            .seed_config_unchecked_for_tests(config.to_gateway_config())
            .await;
        let app = build_http_router(
            AppState::new()
                .with_config(config)
                .with_gateway_manager(manager),
            Some("static-token".to_string()),
            None,
            &McpPreferences::default(),
            &[],
            PeerNotifier::default(),
            true,
            false,
        )
        .expect("router");
        for (path, status) in [
            ("/ops/labby-files/unknown", StatusCode::NOT_FOUND),
            ("/ops", StatusCode::METHOD_NOT_ALLOWED),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("PUT")
                        .uri(path)
                        .header("host", "mcp.example.com")
                        .header("authorization", "Bearer static-token")
                        .body(Body::empty())
                        .expect("request"),
                )
                .await
                .expect("response");
            assert_eq!(response.status(), status, "{path}");
        }
    }
}
