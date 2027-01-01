//! `labby setup` — role-aware Labby onboarding and deployment.
//!
//! Bare `labby setup` interactively configures a server or client. A server can
//! run as a managed native service. `labby setup state` inspects the shared
//! configuration snapshot without running onboarding.
//!
//! Honors `LABBY_SKIP_SETUP=1` and `--no-setup` for CI / power users.
//!
//! OAuth client onboarding uses the existing browser authorization flow.
//! `--no-browser` requires bearer client authentication instead.

use std::future::Future;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;
use serde_json::json;

use crate::config::cli::invalid;
use crate::output::theme::CliTheme;
use crate::output::{OutputFormat, print, write_line};

mod browser_handoff;
#[cfg(feature = "gateway")]
mod chatgpt;
mod client_registration;
mod onboarding;

#[derive(Debug, Args, Default)]
pub struct SetupArgs {
    /// Provision this Ubuntu 26.04 machine for the Labby gateway.
    #[arg(long)]
    pub provision: bool,

    /// Print the provisioning plan and do not mutate anything.
    #[arg(long)]
    pub dry_run: bool,

    /// Confirm provisioning without prompting.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,

    /// Skip dependency installation offers for ChatGPT setup, or runtime installation when provisioning.
    #[arg(long)]
    pub skip_deps: bool,

    /// Configure server authentication or a client; server service installation requires --deployment.
    #[arg(long, value_enum)]
    pub role: Option<SetupRoleArg>,

    /// Connect ChatGPT to local Microsandbox sandboxes through Google OAuth and Tailscale Funnel.
    #[arg(long, conflicts_with_all = ["role", "deployment", "provision", "config_only", "clients", "apply_plan", "bootstrap_static_owner"])]
    pub chatgpt: bool,

    /// Ask about deployment, listen address, port, and authentication instead of using local defaults.
    #[arg(long)]
    pub advanced: bool,

    /// Prepare server authentication, and a token-only server's owner, in LABBY_HOME without installing or starting a service.
    #[arg(long, requires = "role", conflicts_with_all = ["provision", "deployment", "apply_plan", "bootstrap_static_owner"])]
    pub config_only: bool,

    /// Install a managed server explicitly as a native service.
    #[arg(long, value_enum, requires = "role")]
    pub deployment: Option<SetupDeploymentArg>,

    /// Server listen address. Defaults to 127.0.0.1.
    #[arg(long)]
    pub host: Option<String>,

    /// Server listen or published port. Fresh local setup uses 8765 when available, otherwise an available port.
    #[arg(long)]
    pub port: Option<u16>,

    /// Explicit Labby server URL for client mode.
    #[arg(long)]
    pub server_url: Option<String>,

    /// Public browser/OAuth URL for the server.
    #[arg(long)]
    pub public_url: Option<String>,

    /// Server authentication topology. Existing server invocations that pass --oauth google|authelia without --auth keep their historical OAuth + bearer break-glass behavior.
    #[arg(long, value_enum)]
    pub auth: Option<SetupAuthArg>,

    /// OAuth identity provider to configure during setup. Selects exactly one inbound provider.
    #[arg(long, value_enum)]
    pub oauth: Option<SetupOauthArg>,

    /// Register selected installed MCP clients through Labby's protected local bridge.
    #[arg(long, value_enum, value_delimiter = ',')]
    pub clients: Vec<client_registration::ClientArg>,

    /// Accepted and ignored. Installers and scripts written for releases that
    /// offered a desktop app still pass it.
    #[arg(long, hide = true)]
    pub no_desktop: bool,

    /// Internal setup-plan handoff used for privilege elevation.
    #[arg(long, hide = true)]
    pub apply_plan: Option<PathBuf>,

    /// Internal local owner bootstrap used by container onboarding.
    #[arg(long, hide = true)]
    pub bootstrap_static_owner: bool,

    /// Skip onboarding and exit cleanly. Equivalent to LABBY_SKIP_SETUP=1.
    #[arg(long, hide = true)]
    pub no_setup: bool,

    /// Do not open a browser. Client setup requires bearer authentication with this flag.
    #[arg(long, hide = true)]
    pub no_browser: bool,

    #[command(subcommand)]
    pub command: Option<SetupCommand>,
}

#[derive(Debug, Clone, Copy, ValueEnum, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SetupRoleArg {
    Server,
    Client,
}

#[derive(Debug, Clone, Copy, ValueEnum, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SetupDeploymentArg {
    Native,
}

#[derive(Debug, Clone, Copy, ValueEnum, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SetupAuthArg {
    Bearer,
    #[value(name = "oauth")]
    #[serde(rename = "oauth")]
    OAuth,
    Both,
}

#[derive(Debug, Clone, Copy, ValueEnum, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SetupOauthArg {
    None,
    Google,
    Authelia,
}

#[derive(Debug, Subcommand)]
pub enum SetupCommand {
    /// Detect or safely register selected external MCP clients on this computer.
    Clients(client_registration::ClientsArgs),
    /// Show the redacted setup and draft snapshot without changing configuration.
    State,
    /// Manage the local setup draft.
    #[command(skip)]
    Draft(DraftArgs),
    /// Prepare and operate the local project-credential bootstrap flow.
    #[command(skip)]
    AccessBootstrap(AccessBootstrapArgs),
    /// Approve one specific existing-owner identity link while the gateway is stopped.
    #[command(skip)]
    OwnerLinkPrepare(OwnerLinkPrepareArgs),
    /// Approve that people keep their accounts at another login.
    #[command(skip)]
    IdentityMove(IdentityMoveArgs),
    /// Manage the systemd Labby gateway service.
    #[command(skip)]
    HostService(HostServiceArgs),
    /// Check local setup prerequisites without mutating the filesystem.
    Check,
    /// Repair missing local setup prerequisites without contacting external services.
    Repair,
    /// Configure defaults for the ephemeral stdio MCP proxy.
    #[command(skip)]
    Proxy(SetupProxyArgs),
    /// Copy the labby binary into ~/.local/bin so it is callable in your own terminal.
    #[command(skip)]
    Install,
}

#[derive(Debug, Args)]
pub struct IdentityMoveArgs {
    /// Approve the moves. A change of login signs everyone out; a later
    /// correction, only the people it affects. While anything is undecided it
    /// changes nothing and fails. Without it, only show who would move.
    #[arg(long)]
    pub confirm: bool,
    /// The address a person has at the new login, when it is unknown or
    /// differs. Repeat for each person.
    #[arg(long = "person", value_name = "PRINCIPAL=EMAIL", value_parser = parse_person)]
    pub people: Vec<(String, String)>,
    /// Leave this principal behind; the person starts with a new account.
    #[arg(long = "skip", value_name = "PRINCIPAL")]
    pub skipped: Vec<String>,
}

fn parse_person(value: &str) -> Result<(String, String), String> {
    value
        .split_once('=')
        .map(|(principal, email)| (principal.trim(), email.trim()))
        .filter(|(principal, email)| {
            !principal.is_empty() && labby_auth::config::is_plausible_email(email)
        })
        .map(|(principal, email)| (principal.to_owned(), email.to_owned()))
        .ok_or_else(|| "expected PRINCIPAL=EMAIL".to_owned())
}

#[derive(Debug, Args)]
pub struct OwnerLinkPrepareArgs {
    /// Protected JSON approval manifest binding the verified identity and existing project.
    #[arg(long)]
    pub approval_file: PathBuf,
}

#[derive(Debug, Args)]
pub struct AccessBootstrapArgs {
    #[command(subcommand)]
    pub command: AccessBootstrapCommand,
}

#[derive(Debug, Subcommand)]
pub enum AccessBootstrapCommand {
    /// Securely create a one-time proof bundle and client credential.
    Prepare {
        #[arg(long)]
        proof_file: PathBuf,
        #[arg(long)]
        credential_file: PathBuf,
        #[arg(long)]
        organization_name: String,
        #[arg(long)]
        project_name: String,
        #[arg(long)]
        subject: String,
        #[arg(long)]
        loadout_id: String,
        #[arg(long)]
        route_id: String,
        #[arg(long)]
        resource: String,
        #[arg(long, required = true)]
        scope: Vec<String>,
        #[arg(long, default_value_t = 600)]
        ttl: u64,
    },
    /// Submit the prepared request to the running daemon without local mutation.
    Consume {
        #[arg(long)]
        prepare_id: String,
    },
    /// Ask the running daemon for authoritative prepare status.
    Status {
        #[arg(long)]
        prepare_id: String,
    },
    /// Verify a prepare and report its current recovery state.
    Recover {
        #[arg(long)]
        prepare_id: String,
        #[arg(long, conflicts_with = "revoke")]
        complete: bool,
        #[arg(long, conflicts_with = "complete")]
        revoke: bool,
    },
    /// Offline cleanup; requires the daemon to be stopped and durable tombstones.
    Cleanup {
        #[arg(long)]
        prepare_id: String,
    },
}

#[derive(Debug, Args)]
pub struct DraftArgs {
    #[command(subcommand)]
    pub command: DraftCommand,
}

#[derive(Debug, Args)]
pub struct HostServiceArgs {
    #[command(subcommand)]
    pub command: HostServiceCommand,
}

/// When a running Labby may be restarted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Args)]
pub struct WaitArgs {
    /// Wait up to this many minutes until Labby has nothing to do, and change nothing if it still has.
    #[arg(long, value_name = "MINUTES", default_value_t = 30)]
    pub wait: u16,
    /// Restart at once, and cut off what is running.
    #[arg(long, conflicts_with = "wait")]
    pub now: bool,
}

impl WaitArgs {
    fn choice(self) -> crate::dispatch::setup::host_service::Wait {
        use crate::dispatch::setup::host_service::Wait;
        if self.now {
            Wait::Not
        } else {
            Wait::UpTo(std::time::Duration::from_mins(u64::from(self.wait)))
        }
    }
}

#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum HostServiceCommand {
    /// Print the system unit that Labby would install.
    Unit,
    /// Install and start labby.service as a system unit.
    Install {
        /// Copy this labby binary into /usr/local/bin/labby before installing the service.
        #[arg(long)]
        install_self: bool,
        /// Confirm installation and service start.
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
        #[command(flatten)]
        wait: WaitArgs,
    },
    /// Read labby.service status.
    Status,
    /// Restart labby.service.
    Restart {
        /// Copy this labby binary into /usr/local/bin/labby before restarting the service.
        #[arg(long)]
        install_self: bool,
        /// Confirm service restart.
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
        #[command(flatten)]
        wait: WaitArgs,
    },
    /// Restore the verified release retained by the last --install-self upgrade.
    Rollback {
        /// Confirm release rollback.
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },
    /// Stop, disable, and remove labby.service and its optional watchdog units.
    Uninstall {
        /// Confirm service removal.
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum DraftCommand {
    /// Delete ~/.labby/.env.draft without modifying ~/.labby/.env.
    Discard(DraftDiscardArgs),
}

#[derive(Debug, Args)]
pub struct DraftDiscardArgs {
    /// Confirm discard without prompting.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
    /// Print what would be dispatched without executing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct SetupProxyArgs {
    /// Exposure mode to persist.
    #[arg(long, value_enum)]
    pub exposure: Option<crate::proxy::config::ProxyExposure>,
    /// Authentication mode to persist.
    #[arg(long, value_enum)]
    pub auth: Option<crate::proxy::config::ProxyAuthMode>,
    /// MCP HTTP path to persist.
    #[arg(long)]
    pub path: Option<String>,
    /// External Tailscale port, or `random`.
    #[arg(long)]
    pub port: Option<String>,
    /// First candidate in the random external-port range.
    #[arg(long)]
    pub port_range_start: Option<u16>,
    /// Last candidate in the random external-port range.
    #[arg(long)]
    pub port_range_end: Option<u16>,
    /// Environment key used for the proxy bearer secret.
    #[arg(long)]
    pub bearer_token_env: Option<String>,
    /// OAuth scope to require; repeatable and replaces the configured list.
    #[arg(long = "oauth-scope")]
    pub oauth_scopes: Vec<String>,
    /// Ambient environment variable inherited by child servers; repeatable.
    #[arg(long = "inherit-env")]
    pub inherit_env: Vec<String>,
    /// Grace period before forced child shutdown, such as 500ms or 5s.
    #[arg(long = "shutdown-grace", value_parser = crate::cli::duration::milliseconds)]
    pub shutdown_grace_ms: Option<u64>,
    /// Read a bearer secret from stdin without echoing or persisting it in TOML.
    #[arg(long)]
    pub bearer_token_stdin: bool,
    /// Accept existing values and built-in defaults without prompting.
    #[arg(short = 'y', long, alias = "no-confirm")]
    pub yes: bool,
    /// Preview exact file changes without mutating config or secret files.
    #[arg(long)]
    pub dry_run: bool,
}

fn install_self() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let name = exe
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("cannot determine binary name"))?;
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
    let bin_dir = PathBuf::from(home).join(".local").join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let dest = bin_dir.join(name);
    if dest == exe {
        return Ok(dest);
    }
    let tmp = bin_dir.join(format!(".{}.tmp", name.to_string_lossy()));
    std::fs::copy(&exe, &tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, &dest)?;
    let on_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d == bin_dir))
        .unwrap_or(false);
    if !on_path {
        eprintln!(
            "note: {} is not on your PATH; add:  export PATH=\"$HOME/.local/bin:$PATH\"",
            bin_dir.display()
        );
    }
    Ok(dest)
}

/// Repair has no preview implementation; never ignore an explicit dry-run.
fn unsupported_repair_dry_run(dry_run: bool, command: Option<&SetupCommand>) -> bool {
    dry_run && matches!(command, Some(SetupCommand::Repair))
}

#[cfg(test)]
#[path = "setup/repair_dry_run_tests.rs"]
mod repair_dry_run_tests;

pub async fn run(mut args: SetupArgs, format: OutputFormat) -> Result<ExitCode> {
    if (args.config_only || args.chatgpt) && args.command.is_some() {
        anyhow::bail!(invalid(
            "--config-only and --chatgpt cannot be combined with a setup subcommand"
        ));
    }
    if unsupported_repair_dry_run(args.dry_run, args.command.as_ref()) {
        anyhow::bail!("setup repair does not support --dry-run; no repair was run");
    }
    if args.bootstrap_static_owner {
        let paths = crate::installation::InstallationPaths::resolve()?;
        onboarding::bootstrap_static_owner_at(paths.root()).await?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(plan_path) = args.apply_plan.take() {
        return onboarding::apply_plan_file(&plan_path, format).await;
    }
    if args.provision {
        return run_provision(args, format).await;
    }
    if let Some(command) = args.command.take() {
        return run_command(command, format).await;
    }
    if setup_skip_requested() || args.no_setup {
        let theme = CliTheme::from_context(format.render_context());
        eprintln!(
            "{}",
            theme.muted(
                "setup skipped (LABBY_SKIP_SETUP=1 or --no-setup); run `labby setup` manually when ready"
            )
        );
        return Ok(ExitCode::SUCCESS);
    }
    if args.skip_deps && !args.chatgpt && args.role.is_some() {
        anyhow::bail!(invalid(
            "--skip-deps is only valid with --provision or --chatgpt"
        ));
    }

    onboarding::run(args, format).await
}

async fn run_provision(args: SetupArgs, format: OutputFormat) -> Result<ExitCode> {
    if args.command.is_some() {
        anyhow::bail!(invalid(
            "--provision cannot be combined with a setup subcommand"
        ));
    }
    let mut yes = args.yes;
    let plan = crate::dispatch::setup::provision::provision_plan_text(args.skip_deps);
    if !format.is_json() {
        write_line(plan)?;
    }
    if !args.dry_run {
        crate::dispatch::setup::provision::ensure_supported_host(args.skip_deps)?;
    }
    if !args.dry_run && !yes {
        if !crate::cli::helpers::interactive_allowed() {
            return Err(crate::dispatch::error::ToolError::Sdk {
                sdk_kind: "confirmation_required".into(),
                message: "setup --provision requires --yes when interactive confirmation is disabled. Review the operation before confirming; no operation was executed.".into(),
            }.into());
        }
        eprint!("Proceed? [y/N] ");
        io::stderr().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        yes = matches!(answer.trim(), "y" | "Y" | "yes" | "YES");
        if !yes {
            return Err(crate::cli::helpers::cancelled_by_user("`setup --provision`").into());
        }
    }
    let outcome = crate::dispatch::setup::provision::provision(
        crate::dispatch::setup::provision::ProvisionOptions {
            dry_run: args.dry_run,
            yes,
            skip_deps: args.skip_deps,
        },
    )
    .await?;
    if format.is_json() {
        print(&serde_json::to_value(outcome)?, format)?;
    } else if outcome.dry_run {
        for problem in &outcome.problems {
            write_line(format_args!("cannot provision this machine: {problem}"))?;
        }
        write_line("dry-run complete; no changes made")?;
    } else {
        write_line(format_args!(
            "provision complete: executed={}, skipped={}",
            outcome.executed.len(),
            outcome.skipped.len()
        ))?;
    }
    Ok(ExitCode::SUCCESS)
}

async fn run_command(command: SetupCommand, format: OutputFormat) -> Result<ExitCode> {
    match command {
        SetupCommand::Clients(args) => {
            client_registration::run(args, format).await?;
        }
        SetupCommand::State => {
            let snapshot = crate::dispatch::setup::dispatch("state", json!({})).await?;
            print(&snapshot, format)?;
        }
        SetupCommand::Draft(args) => {
            run_draft_command(args, format).await?;
        }
        SetupCommand::OwnerLinkPrepare(args) => {
            let outcome = crate::dispatch::setup::owner_link::prepare(args.approval_file).await?;
            print(&outcome, format)?;
        }
        SetupCommand::IdentityMove(args) => {
            let report = crate::dispatch::setup::identity_move::run(
                crate::dispatch::setup::identity_move::MoveOptions {
                    confirm: args.confirm,
                    named: args.people,
                    skipped: args.skipped,
                },
            )
            .await?;
            print(&report, format)?;
            if report.plan.is_blocked() {
                return Ok(ExitCode::FAILURE);
            }
        }
        SetupCommand::AccessBootstrap(args) => match args.command {
            AccessBootstrapCommand::Prepare {
                proof_file,
                credential_file,
                organization_name,
                project_name,
                subject,
                loadout_id,
                route_id,
                resource,
                scope,
                ttl,
            } => {
                let outcome = crate::dispatch::setup::prepare_access_bootstrap(
                    crate::dispatch::setup::AccessBootstrapPrepare {
                        proof_file,
                        credential_file,
                        organization_name,
                        project_name,
                        subject,
                        loadout_id,
                        route_id,
                        resource,
                        scopes: scope,
                        ttl_seconds: ttl,
                    },
                )
                .await?;
                print(&serde_json::to_value(outcome)?, format)?;
            }
            AccessBootstrapCommand::Consume { prepare_id } => {
                let outcome = crate::dispatch::setup::consume_prepare(&prepare_id).await?;
                print(&outcome, format)?;
            }
            AccessBootstrapCommand::Status { prepare_id } => {
                let outcome = crate::dispatch::setup::status_prepare(&prepare_id).await?;
                print(&outcome, format)?;
            }
            AccessBootstrapCommand::Recover {
                prepare_id,
                complete,
                revoke,
            } => {
                let journal = crate::dispatch::setup::recover_prepare(&prepare_id)?;
                let journal = if complete {
                    crate::dispatch::setup::complete_prepare(&prepare_id).await?
                } else if revoke {
                    crate::dispatch::setup::revoke_prepare(&prepare_id).await?
                } else {
                    journal
                };
                print(&serde_json::to_value(journal)?, format)?;
            }
            AccessBootstrapCommand::Cleanup { prepare_id } => {
                let journal = crate::dispatch::setup::cleanup_prepare(&prepare_id).await?;
                print(&serde_json::to_value(journal)?, format)?;
            }
        },
        SetupCommand::HostService(args) => {
            return run_host_service_command(args, format).await;
        }
        SetupCommand::Check => {
            let value = crate::dispatch::setup::dispatch("check", json!({})).await?;
            print(&value, format)?;
        }
        SetupCommand::Repair => {
            let value = crate::dispatch::setup::dispatch("repair", json!({})).await?;
            print(&value, format)?;
        }
        SetupCommand::Proxy(args) => {
            run_setup_proxy(args, format).await?;
        }
        SetupCommand::Install => {
            let dest = install_self()?;
            if format.is_json() {
                print(&json!({ "path": dest.to_string_lossy() }), format)?;
            } else {
                write_line(format_args!("installed -> {}", dest.display()))?;
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn run_setup_proxy(args: SetupProxyArgs, format: OutputFormat) -> Result<()> {
    if !args.yes && !args.dry_run && !crate::cli::helpers::interactive_allowed() {
        return Err(crate::dispatch::error::ToolError::Sdk {
                sdk_kind: "confirmation_required".into(),
                message: "config proxy set requires --yes when interactive confirmation is disabled. Review the operation before confirming; no operation was executed.".into(),
            }.into());
    }

    let home = crate::dispatch::helpers::lab_home();
    let config_path = home.join("config.toml");
    let mut preferences = crate::config::load_toml(&[config_path])?.proxy;
    apply_proxy_setup_overrides(&mut preferences, &args)?;
    if !args.yes && !args.dry_run {
        let stdin = io::stdin();
        let mut input = stdin.lock();
        let mut output = io::stderr().lock();
        preferences = prompt_proxy_preferences(preferences, &mut input, &mut output)?;
    }

    let bearer_token = if args.bearer_token_stdin {
        let mut token = String::new();
        io::stdin().read_line(&mut token)?;
        let token = token.trim().to_string();
        if token.is_empty() {
            anyhow::bail!(invalid("--bearer-token-stdin received an empty token"));
        }
        Some(token)
    } else {
        None
    };
    let params = json!({
        "preferences": preferences,
        "bearer_token": bearer_token,
        "dry_run": args.dry_run,
    });
    let value = crate::dispatch::setup::dispatch("proxy.configure", params).await?;
    print(&value, format)?;
    Ok(())
}

fn apply_proxy_setup_overrides(
    preferences: &mut crate::proxy::config::ProxyPreferences,
    args: &SetupProxyArgs,
) -> Result<()> {
    if let Some(exposure) = args.exposure {
        preferences.exposure = exposure;
    }
    if let Some(auth) = args.auth {
        preferences.auth = auth;
    }
    if args.bearer_token_stdin {
        preferences.auth = crate::proxy::config::ProxyAuthMode::Bearer;
    }
    if let Some(path) = &args.path {
        preferences.path.clone_from(path);
    }
    if let Some(port) = &args.port {
        preferences.port = parse_proxy_setup_port(port)?;
    }
    if let Some(start) = args.port_range_start {
        preferences.port_range_start = start;
    }
    if let Some(end) = args.port_range_end {
        preferences.port_range_end = end;
    }
    if let Some(key) = &args.bearer_token_env {
        preferences.bearer_token_env.clone_from(key);
    }
    if !args.oauth_scopes.is_empty() {
        preferences.oauth_scopes.clone_from(&args.oauth_scopes);
    }
    if !args.inherit_env.is_empty() {
        preferences.inherit_env.clone_from(&args.inherit_env);
    }
    if let Some(grace) = args.shutdown_grace_ms {
        preferences.shutdown_grace_ms = grace;
    }
    preferences.validate().map_err(invalid_proxy_setting)
}

/// Name the option behind a refused proxy setting. Nothing is saved before the
/// settings are valid.
fn invalid_proxy_setting(error: crate::proxy::config::ProxyConfigError) -> anyhow::Error {
    use crate::proxy::config::ProxyConfigError as Refused;

    let options = match &error {
        Refused::InvalidPath { .. } => "--path",
        Refused::InvalidPortRange { .. } => "--port-range-start and --port-range-end",
        Refused::PrivilegedPortRange { .. } => "--port-range-start",
        Refused::InvalidFixedPort | Refused::InvalidFunnelPort { .. } => "--port",
        Refused::TailnetAuthRequiresTailscale | Refused::FunnelRequiresOauth => {
            "--exposure and --auth"
        }
        Refused::EmptyBearerTokenEnv => "--bearer-token-env",
        Refused::InvalidEnvName { .. } => "--bearer-token-env and --inherit-env",
        Refused::MissingOauthScopes | Refused::InvalidOauthScope => "--oauth-scope",
        Refused::InvalidShutdownGrace { .. } => "--shutdown-grace",
    };
    invalid(format!("{error}. Check {options}.")).into()
}

fn parse_proxy_setup_port(value: &str) -> Result<crate::proxy::config::ProxyPortPreference> {
    if value.eq_ignore_ascii_case("random") {
        return Ok(crate::proxy::config::ProxyPortPreference::default());
    }
    let port = value
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| invalid("--port must be `random` or an integer from 1 to 65535"))?;
    Ok(crate::proxy::config::ProxyPortPreference::Fixed(port))
}

fn prompt_proxy_preferences(
    mut preferences: crate::proxy::config::ProxyPreferences,
    input: &mut impl io::BufRead,
    output: &mut impl Write,
) -> Result<crate::proxy::config::ProxyPreferences> {
    use crate::proxy::config::{ProxyAuthMode, ProxyExposure};

    let exposure = prompt_value(
        input,
        output,
        "Exposure (tailscale/funnel/local)",
        match preferences.exposure {
            ProxyExposure::Tailscale => "tailscale",
            ProxyExposure::Funnel => "funnel",
            ProxyExposure::Local => "local",
        },
    )?;
    preferences.exposure = match exposure.to_ascii_lowercase().as_str() {
        "tailscale" => ProxyExposure::Tailscale,
        "funnel" => ProxyExposure::Funnel,
        "local" => ProxyExposure::Local,
        _ => anyhow::bail!(invalid(
            "exposure must be `tailscale`, `funnel`, or `local`"
        )),
    };
    let auth = prompt_value(
        input,
        output,
        "Auth (tailnet/bearer/oauth/none)",
        match preferences.auth {
            ProxyAuthMode::Tailnet => "tailnet",
            ProxyAuthMode::Bearer => "bearer",
            ProxyAuthMode::Oauth => "oauth",
            ProxyAuthMode::None => "none",
        },
    )?;
    preferences.auth = match auth.to_ascii_lowercase().as_str() {
        "tailnet" => ProxyAuthMode::Tailnet,
        "bearer" => ProxyAuthMode::Bearer,
        "oauth" => ProxyAuthMode::Oauth,
        "none" => ProxyAuthMode::None,
        _ => anyhow::bail!(invalid(
            "auth must be `tailnet`, `bearer`, `oauth`, or `none`"
        )),
    };
    preferences.path = prompt_value(input, output, "MCP path", &preferences.path)?;
    let default_port = preferences
        .port
        .fixed()
        .map_or_else(|| "random".to_string(), |port| port.to_string());
    preferences.port = parse_proxy_setup_port(&prompt_value(
        input,
        output,
        "External port",
        &default_port,
    )?)?;
    if preferences.port.fixed().is_none() {
        preferences.port_range_start = prompt_port(
            input,
            output,
            "Random port range start",
            preferences.port_range_start,
        )?;
        preferences.port_range_end = prompt_port(
            input,
            output,
            "Random port range end",
            preferences.port_range_end,
        )?;
    }
    preferences.validate().map_err(invalid_proxy_setting)?;
    writeln!(
        output,
        "Proxy defaults selected; secrets will not be displayed."
    )?;
    Ok(preferences)
}

fn prompt_port(
    input: &mut impl io::BufRead,
    output: &mut impl Write,
    label: &str,
    default: u16,
) -> Result<u16> {
    prompt_value(input, output, label, &default.to_string())?
        .parse()
        .map_err(|_| invalid(format!("{label} must be an integer from 1024 to 65535")).into())
}

fn prompt_value(
    input: &mut impl io::BufRead,
    output: &mut impl Write,
    label: &str,
    default: &str,
) -> Result<String> {
    write!(output, "{label} [{default}]: ")?;
    output.flush()?;
    let mut answer = String::new();
    let read = input.read_line(&mut answer)?;
    if read == 0 {
        anyhow::bail!(invalid(
            "config proxy set input ended before configuration was complete"
        ));
    }
    let answer = answer.trim();
    Ok(if answer.is_empty() {
        default.to_string()
    } else {
        answer.to_string()
    })
}

fn setup_skip_requested() -> bool {
    std::env::var("LABBY_SKIP_SETUP").as_deref() == Ok("1")
}

async fn run_host_service_command(args: HostServiceArgs, format: OutputFormat) -> Result<ExitCode> {
    match args.command {
        HostServiceCommand::Unit => {
            run_host_service_logged(
                "host_service.unit",
                format,
                crate::dispatch::setup::host_service::unit,
            )
            .await?;
        }
        HostServiceCommand::Install {
            install_self: install_self_flag,
            yes,
            wait,
        } => {
            require_host_service_confirmation("install", yes)?;
            if install_self_flag {
                let source = std::env::current_exe()?;
                run_host_service_logged("host_service.install", format, || async move {
                    crate::dispatch::setup::host_service::install_self_transaction(
                        &source,
                        wait.choice(),
                    )
                    .await
                })
                .await?;
                return Ok(ExitCode::SUCCESS);
            }
            run_host_service_logged("host_service.install", format, || {
                crate::dispatch::setup::host_service::install(wait.choice())
            })
            .await?;
        }
        HostServiceCommand::Status => {
            let mut exit = ExitCode::FAILURE;
            let report_exit = &mut exit;
            run_host_service_logged("host_service.status", format, move || async move {
                let status = crate::dispatch::setup::host_service::status().await?;
                *report_exit = host_service_status_exit(status.installed, status.local_ready);
                Ok(status)
            })
            .await?;
            return Ok(exit);
        }
        HostServiceCommand::Restart {
            install_self: install_self_flag,
            yes,
            wait,
        } => {
            require_host_service_confirmation("restart", yes)?;
            if install_self_flag {
                let source = std::env::current_exe()?;
                run_host_service_logged("host_service.restart", format, || async move {
                    crate::dispatch::setup::host_service::install_self_transaction(
                        &source,
                        wait.choice(),
                    )
                    .await
                })
                .await?;
                return Ok(ExitCode::SUCCESS);
            }
            run_host_service_logged("host_service.restart", format, || {
                crate::dispatch::setup::host_service::restart(wait.choice())
            })
            .await?;
        }
        HostServiceCommand::Rollback { yes } => {
            require_host_service_confirmation("rollback", yes)?;
            run_host_service_logged(
                "host_service.rollback",
                format,
                crate::dispatch::setup::host_service::rollback_previous_release,
            )
            .await?;
        }
        HostServiceCommand::Uninstall { yes } => {
            require_host_service_confirmation("uninstall", yes)?;
            run_host_service_logged(
                "host_service.uninstall",
                format,
                crate::dispatch::setup::host_service::uninstall,
            )
            .await?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// A status command succeeds only when the reported installation is ready.
fn host_service_status_exit(installed: bool, ready: Option<bool>) -> ExitCode {
    if installed && ready == Some(true) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
#[path = "setup/host_service_status_tests.rs"]
mod host_service_status_tests;

fn require_host_service_confirmation(action: &str, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    let error = crate::dispatch::error::ToolError::ConfirmationRequired {
        message: format!(
            "labby host service {action} was not executed because confirmation is required; review its effects, then pass -y/--yes to confirm"
        ),
    };
    Err(anyhow::anyhow!(
        "{}",
        serde_json::to_string(&error).unwrap_or_else(|_| error.to_string())
    ))
}

async fn run_host_service_logged<F, Fut, T>(
    action: &'static str,
    format: OutputFormat,
    operation: F,
) -> Result<()>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, crate::dispatch::error::ToolError>>,
    T: Serialize,
{
    crate::cli::helpers::run_action_command(
        "setup",
        action.to_string(),
        json!({}),
        format,
        |_action, _params| async move {
            let value = operation().await?;
            serde_json::to_value(value).map_err(|err| crate::dispatch::error::ToolError::Sdk {
                sdk_kind: "internal_error".to_string(),
                message: err.to_string(),
            })
        },
    )
    .await?;
    Ok(())
}

async fn run_draft_command(args: DraftArgs, format: OutputFormat) -> Result<()> {
    match args.command {
        DraftCommand::Discard(args) => {
            let params = json!({});
            if args.dry_run {
                crate::cli::helpers::print_dry_run("setup", "draft.discard", &params, format)?;
                return Ok(());
            }
            crate::cli::helpers::run_confirmable_action_command(
                "setup",
                crate::dispatch::setup::ACTIONS,
                "draft.discard".to_string(),
                params,
                args.yes,
                format,
                |action, params| async move {
                    crate::dispatch::setup::dispatch(&action, params).await
                },
            )
            .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::panic)]
mod wait_tests;

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;
    use clap::Parser as _;

    #[test]
    fn interactive_proxy_setup_preserves_case_sensitive_path() {
        let mut input = io::Cursor::new("local\nnone\n/McpServer\nrandom\n50000\n51000\n");
        let mut output = Vec::new();
        let preferences = prompt_proxy_preferences(
            crate::proxy::config::ProxyPreferences::default(),
            &mut input,
            &mut output,
        )
        .expect("interactive proxy preferences");

        assert_eq!(preferences.path, "/McpServer");
        assert_eq!(preferences.port_range_start, 50_000);
        assert_eq!(preferences.port_range_end, 51_000);
    }

    #[tokio::test]
    async fn no_setup_flag_exits_cleanly() {
        let code = run(
            SetupArgs {
                no_setup: true,
                no_browser: true,
                ..Default::default()
            },
            OutputFormat::from_json_flag(
                true,
                crate::output::ColorPolicy::Plain,
                crate::output::RenderEnv::stdout(),
            ),
        )
        .await
        .unwrap();
        assert_eq!(code, ExitCode::SUCCESS);
    }

    #[test]
    fn bare_setup_parses_without_a_subcommand() {
        let cli = crate::cli::Cli::try_parse_from(["labby", "setup", "-y"]).unwrap();
        let crate::cli::Command::Setup(args) = cli.command.into_operation() else {
            panic!("expected setup command");
        };

        assert!(args.command.is_none());
        assert!(!args.provision);
        assert!(!args.dry_run);
        assert!(args.yes);
    }

    #[test]
    fn parses_setup_auth_topology_and_oauth_provider_separately() {
        let cli = crate::cli::Cli::try_parse_from([
            "labby", "setup", "--role", "server", "--auth", "oauth", "--oauth", "google", "--yes",
        ])
        .unwrap();
        let crate::cli::Command::Setup(args) = cli.command.into_operation() else {
            panic!("expected setup command");
        };
        assert_eq!(args.auth, Some(SetupAuthArg::OAuth));
        assert_eq!(args.oauth, Some(SetupOauthArg::Google));
    }

    #[test]
    fn owner_link_prepare_requires_an_explicit_approval_file() {
        assert!(crate::cli::Cli::try_parse_from(["labby", "auth", "owner", "link"]).is_err());
        let cli = crate::cli::Cli::try_parse_from([
            "labby",
            "auth",
            "owner",
            "link",
            "--approval-file",
            "/private/owner-approval.json",
        ])
        .unwrap();
        assert!(matches!(
            cli.command.into_operation(),
            crate::cli::Command::Setup(SetupArgs {
                command: Some(SetupCommand::OwnerLinkPrepare(OwnerLinkPrepareArgs { approval_file })),
                ..
            }) if approval_file.as_path() == std::path::Path::new("/private/owner-approval.json")
        ));
    }

    #[test]
    fn identity_move_takes_people_and_principals_to_skip() {
        let parse = |arguments: &[&str]| {
            crate::cli::Cli::try_parse_from(
                ["labby", "auth", "identity", "move"]
                    .into_iter()
                    .chain(arguments.iter().copied()),
            )
        };
        let cli = parse(&[
            "--confirm",
            "--person",
            "member-1=ana@corp.example",
            "--skip",
            "member-2",
        ])
        .unwrap();
        let crate::cli::Command::Setup(SetupArgs {
            command: Some(SetupCommand::IdentityMove(args)),
            ..
        }) = cli.command.into_operation()
        else {
            panic!("expected the identity move command");
        };
        assert!(args.confirm);
        assert_eq!(
            args.people,
            [("member-1".to_owned(), "ana@corp.example".to_owned())]
        );
        assert_eq!(args.skipped, ["member-2"]);
        assert!(matches!(
            parse(&[]).unwrap().command.into_operation(),
            crate::cli::Command::Setup(SetupArgs {
                command: Some(SetupCommand::IdentityMove(IdentityMoveArgs {
                    confirm: false,
                    ..
                })),
                ..
            })
        ));
        for person in [
            "ana@corp.example",
            "member-1=",
            "=a@b",
            "member-1=ana",
            "member-1=ana@@corp.example",
            "member-1=ana b@corp.example",
        ] {
            assert!(parse(&["--person", person]).is_err(), "{person}");
        }
    }

    #[test]
    fn parses_setup_state_check_and_repair_subcommands() {
        for command in ["state", "check", "repair"] {
            let cli = crate::cli::Cli::try_parse_from(["labby", "setup", command]).unwrap();
            let crate::cli::Command::Setup(args) = cli.command.into_operation() else {
                panic!("expected setup command");
            };
            match (command, args.command) {
                ("state", Some(SetupCommand::State)) => {}
                ("check", Some(SetupCommand::Check)) => {}
                ("repair", Some(SetupCommand::Repair)) => {}
                _ => panic!("unexpected setup subcommand for {command}"),
            }
        }
    }

    #[test]
    fn parses_setup_provision_flags() {
        let cli = crate::cli::Cli::try_parse_from([
            "labby",
            "setup",
            "--provision",
            "--dry-run",
            "--skip-deps",
        ])
        .unwrap();
        let crate::cli::Command::Setup(args) = cli.command.into_operation() else {
            panic!("expected setup command");
        };

        assert!(args.provision);
        assert!(args.dry_run);
        assert!(args.skip_deps);
        assert!(args.command.is_none());
    }

    #[test]
    fn parses_setup_draft_discard_subcommand() {
        let cli =
            crate::cli::Cli::try_parse_from(["labby", "config", "draft", "discard", "-y"]).unwrap();
        let crate::cli::Command::Setup(args) = cli.command.into_operation() else {
            panic!("expected setup command");
        };
        let Some(SetupCommand::Draft(DraftArgs {
            command: DraftCommand::Discard(discard),
        })) = args.command
        else {
            panic!("expected setup draft discard subcommand");
        };
        assert!(discard.yes);
    }

    const PATIENT: WaitArgs = WaitArgs {
        wait: 30,
        now: false,
    };

    #[test]
    fn parses_host_service_subcommands() {
        for (command, flag, expected) in [
            ("unit", None, HostServiceCommand::Unit),
            (
                "install",
                Some("-y"),
                HostServiceCommand::Install {
                    install_self: false,
                    yes: true,
                    wait: PATIENT,
                },
            ),
            ("status", None, HostServiceCommand::Status),
            (
                "restart",
                Some("-y"),
                HostServiceCommand::Restart {
                    install_self: false,
                    yes: true,
                    wait: PATIENT,
                },
            ),
            (
                "uninstall",
                Some("-y"),
                HostServiceCommand::Uninstall { yes: true },
            ),
            (
                "rollback",
                Some("-y"),
                HostServiceCommand::Rollback { yes: true },
            ),
            (
                "restart",
                Some("--no-confirm"),
                HostServiceCommand::Restart {
                    install_self: false,
                    yes: true,
                    wait: PATIENT,
                },
            ),
        ] {
            let mut args = vec!["labby", "host", "service", command];
            if let Some(flag) = flag {
                args.push(flag);
            }
            let cli = crate::cli::Cli::try_parse_from(args).unwrap();
            let crate::cli::Command::Setup(args) = cli.command.into_operation() else {
                panic!("expected setup command");
            };
            let Some(SetupCommand::HostService(HostServiceArgs { command: actual })) = args.command
            else {
                panic!("expected setup host-service subcommand");
            };
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn parses_host_service_install_self_flag() {
        for (subcommand, expected) in [
            (
                "install",
                HostServiceCommand::Install {
                    install_self: true,
                    yes: true,
                    wait: PATIENT,
                },
            ),
            (
                "restart",
                HostServiceCommand::Restart {
                    install_self: true,
                    yes: true,
                    wait: PATIENT,
                },
            ),
        ] {
            let cli = crate::cli::Cli::try_parse_from([
                "labby",
                "host",
                "service",
                subcommand,
                "--install-self",
                "-y",
            ])
            .unwrap();
            let crate::cli::Command::Setup(args) = cli.command.into_operation() else {
                panic!("expected setup command");
            };
            let Some(SetupCommand::HostService(HostServiceArgs { command })) = args.command else {
                panic!("expected setup host-service subcommand");
            };
            assert_eq!(command, expected);
        }
    }

    #[tokio::test]
    async fn host_service_destructive_commands_require_confirmation_envelope() {
        for command in [
            HostServiceCommand::Install {
                install_self: false,
                yes: false,
                wait: PATIENT,
            },
            HostServiceCommand::Restart {
                install_self: false,
                yes: false,
                wait: PATIENT,
            },
            HostServiceCommand::Uninstall { yes: false },
        ] {
            let err = run_host_service_command(
                HostServiceArgs { command },
                OutputFormat::from_json_flag(
                    true,
                    crate::output::ColorPolicy::Plain,
                    crate::output::RenderEnv::stdout(),
                ),
            )
            .await
            .unwrap_err();
            let envelope: serde_json::Value = serde_json::from_str(&err.to_string()).unwrap();

            assert_eq!(envelope["kind"], "confirmation_required");
        }
    }
}
