//! `labby setup` — role-aware Labby onboarding and deployment.
//!
//! Bare `labby setup` interactively configures a server or client, with native
//! and Incus server backends where supported. `labby setup state` inspects the
//! shared configuration snapshot without running onboarding.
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

use crate::output::theme::CliTheme;
use crate::output::{OutputFormat, print};

mod browser_handoff;
#[cfg(feature = "gateway")]
mod chatgpt;
mod client_registration;
mod onboarding;
#[cfg(all(feature = "tailcat", feature = "gateway", unix))]
mod tailcat;

const DEFAULT_INCUS_SSH_KEY_PATH: &str = "/home/labby/.ssh/id_ed25519";

#[derive(Debug, Args, Default)]
pub struct SetupArgs {
    /// Provision this Ubuntu 26.04/Incus box for the Labby gateway.
    #[arg(long)]
    pub provision: bool,

    /// Print the default Incus/provisioning plan and do not mutate anything.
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
    #[arg(long, conflicts_with_all = ["role", "deployment", "provision", "config_only", "desktop", "clients", "apply_plan", "bootstrap_static_owner"])]
    pub chatgpt: bool,

    /// Prepare native dashboard access through Tailcat without installing a daemon.
    #[arg(long, conflicts_with_all = ["role", "deployment", "provision", "config_only", "desktop", "clients", "apply_plan", "bootstrap_static_owner", "chatgpt"])]
    pub tailcat: bool,

    /// Ask about deployment, listen address, port, and authentication instead of using local defaults.
    #[arg(long)]
    pub advanced: bool,

    /// Prepare server authentication in LABBY_HOME without installing or starting a service.
    #[arg(long, requires = "role", conflicts_with_all = ["provision", "deployment", "desktop", "apply_plan", "bootstrap_static_owner"])]
    pub config_only: bool,

    /// Install a managed server explicitly: native service or isolated Incus container.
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

    /// Install the Labby desktop app when a published package is available for this platform.
    #[arg(long, conflicts_with = "no_desktop")]
    pub desktop: bool,

    /// Do not install the Labby desktop app.
    #[arg(long, conflicts_with = "desktop")]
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
    Incus,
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
    /// Validate or apply local Incus backup policy.
    #[command(skip)]
    Incusbackup(IncusBackupArgs),
    /// Bootstrap container SSH trust from the host ~/.ssh/config.
    #[command(skip)]
    IncusSsh(IncusSshArgs),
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
    },
    /// Restore the verified release retained by the last --install-self upgrade.
    Rollback {
        /// Confirm release rollback.
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },
    /// Stop, disable, and remove labby.service.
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

#[derive(Debug, Args)]
pub struct IncusBackupArgs {
    #[command(subcommand)]
    pub command: IncusBackupCommand,
}

#[derive(Debug, Args)]
pub struct IncusSshArgs {
    #[command(subcommand)]
    pub command: IncusSshCommand,
}

#[derive(Debug, Subcommand)]
pub enum IncusSshCommand {
    /// Generate an id_ed25519 key in the container and authorize it on configured hosts.
    Bootstrap {
        /// Incus container name.
        #[arg(long, default_value = "labby")]
        container: String,
        /// User inside the Incus container.
        #[arg(long, default_value = "labby")]
        user: String,
        /// Host SSH config to read.
        #[arg(long)]
        ssh_config: Option<PathBuf>,
        /// Private key path inside the container.
        #[arg(long, default_value = DEFAULT_INCUS_SSH_KEY_PATH, hide_default_value = true)]
        key_path: String,
        /// Print the plan without mutating the container or remote hosts.
        #[arg(long)]
        dry_run: bool,
        /// Only process hosts whose alias or HostName matches this filter. Repeatable.
        #[arg(long)]
        include: Vec<String>,
        /// Skip hosts whose alias or HostName matches this filter. Repeatable.
        #[arg(long)]
        exclude: Vec<String>,
        /// Abort on the first failed host instead of continuing and reporting failures.
        #[arg(long, conflicts_with = "continue_on_error")]
        fail_fast: bool,
        /// Continue past failed hosts and report them at the end (default).
        #[arg(long)]
        continue_on_error: bool,
        /// Install a sanitized SSH config into the container. Default for unfiltered runs.
        #[arg(long, conflicts_with = "no_install_config")]
        install_config: bool,
        /// Do not install a sanitized SSH config into the container. Default for filtered runs.
        #[arg(long, conflicts_with = "install_config")]
        no_install_config: bool,
        /// SSH connection timeout in seconds.
        #[arg(long, default_value_t = 10)]
        timeout_seconds: u64,
        /// Confirm remote authorized_keys updates.
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },
    /// Verify container-side SSH access to configured hosts.
    Verify {
        /// Incus container name.
        #[arg(long, default_value = "labby")]
        container: String,
        /// User inside the Incus container.
        #[arg(long, default_value = "labby")]
        user: String,
        /// Host SSH config to read.
        #[arg(long)]
        ssh_config: Option<PathBuf>,
        /// Private key path inside the container.
        #[arg(long, default_value = DEFAULT_INCUS_SSH_KEY_PATH, hide_default_value = true)]
        key_path: String,
        /// Only process hosts whose alias or HostName matches this filter. Repeatable.
        #[arg(long)]
        include: Vec<String>,
        /// Skip hosts whose alias or HostName matches this filter. Repeatable.
        #[arg(long)]
        exclude: Vec<String>,
        /// Abort on the first failed host instead of continuing and reporting failures.
        #[arg(long, conflicts_with = "continue_on_error")]
        fail_fast: bool,
        /// Continue past failed hosts and report them at the end (default).
        #[arg(long)]
        continue_on_error: bool,
        /// Refresh the sanitized SSH config before verifying. Default for unfiltered runs.
        #[arg(long, conflicts_with = "no_install_config")]
        install_config: bool,
        /// Do not refresh the sanitized SSH config before verifying. Default for filtered runs.
        #[arg(long, conflicts_with = "install_config")]
        no_install_config: bool,
        /// SSH connection timeout in seconds.
        #[arg(long, default_value_t = 10)]
        timeout_seconds: u64,
    },
}

#[derive(Debug, Subcommand)]
pub enum IncusBackupCommand {
    /// Validate a backup policy YAML without mutating Incus.
    Validate {
        /// Backup policy YAML to validate.
        #[arg(long, default_value = ".config/incus/labby-backup.yaml")]
        config: PathBuf,
    },
    /// Apply a backup policy YAML to an Incus instance.
    Apply {
        /// Incus container name.
        #[arg(long)]
        name: String,
        /// Backup policy YAML to apply.
        #[arg(long, default_value = ".config/incus/labby-backup.yaml")]
        config: PathBuf,
        /// Print the changes without mutating Incus.
        #[arg(long)]
        dry_run: bool,
        /// Confirm applying the backup policy without prompting.
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },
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

pub async fn run(mut args: SetupArgs, format: OutputFormat) -> Result<ExitCode> {
    if (args.config_only || args.chatgpt) && args.command.is_some() {
        anyhow::bail!("--config-only and --chatgpt cannot be combined with a setup subcommand");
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
        anyhow::bail!("--skip-deps is only valid with --provision or ChatGPT sandbox setup");
    }

    onboarding::run(args, format).await
}

async fn run_provision(args: SetupArgs, format: OutputFormat) -> Result<ExitCode> {
    if args.command.is_some() {
        anyhow::bail!("--provision cannot be combined with a setup subcommand");
    }
    let mut yes = args.yes;
    let plan = crate::dispatch::setup::provision::provision_plan_text(args.skip_deps);
    if !format.is_json() {
        println!("{plan}");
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
            anyhow::bail!("setup --provision cancelled");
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
        println!("dry-run complete; no changes made");
    } else {
        println!(
            "provision complete: executed={}, skipped={}",
            outcome.executed.len(),
            outcome.skipped.len()
        );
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
            run_host_service_command(args, format).await?;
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
        SetupCommand::Incusbackup(args) => {
            run_incus_backup_command(args, format).await?;
        }
        SetupCommand::IncusSsh(args) => {
            run_incus_ssh_command(args, format).await?;
        }
        SetupCommand::Install => {
            let dest = install_self()?;
            println!("installed -> {}", dest.display());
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
            anyhow::bail!("--bearer-token-stdin received an empty token");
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
    preferences.validate().map_err(anyhow::Error::from)
}

fn parse_proxy_setup_port(value: &str) -> Result<crate::proxy::config::ProxyPortPreference> {
    if value.eq_ignore_ascii_case("random") {
        return Ok(crate::proxy::config::ProxyPortPreference::default());
    }
    let port = value
        .parse::<u16>()
        .map_err(|_| anyhow::anyhow!("--port must be `random` or an integer from 1 to 65535"))?;
    if port == 0 {
        anyhow::bail!("--port must not be zero");
    }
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
        _ => anyhow::bail!("exposure must be `tailscale`, `funnel`, or `local`"),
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
        _ => anyhow::bail!("auth must be `tailnet`, `bearer`, `oauth`, or `none`"),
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
        preferences.port_range_start = prompt_value(
            input,
            output,
            "Random port range start",
            &preferences.port_range_start.to_string(),
        )?
        .parse()?;
        preferences.port_range_end = prompt_value(
            input,
            output,
            "Random port range end",
            &preferences.port_range_end.to_string(),
        )?
        .parse()?;
    }
    preferences.validate().map_err(anyhow::Error::from)?;
    writeln!(
        output,
        "Proxy defaults selected; secrets will not be displayed."
    )?;
    Ok(preferences)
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
        anyhow::bail!("config proxy set input ended before configuration was complete");
    }
    let answer = answer.trim();
    Ok(if answer.is_empty() {
        default.to_string()
    } else {
        answer.to_string()
    })
}

async fn run_incus_ssh_command(args: IncusSshArgs, format: OutputFormat) -> Result<()> {
    match args.command {
        IncusSshCommand::Bootstrap {
            container,
            user,
            ssh_config,
            key_path,
            dry_run,
            include,
            exclude,
            fail_fast,
            continue_on_error: _,
            install_config,
            no_install_config,
            timeout_seconds,
            yes,
        } => {
            let options = incus_ssh_options(IncusSshOptionInput {
                container,
                user,
                ssh_config,
                key_path,
                fail_fast,
                include,
                exclude,
                install_config,
                no_install_config,
                dry_run,
                timeout_seconds,
            });
            let plan = crate::dispatch::setup::incus::incus_ssh_bootstrap_plan(&options)?;
            if format.is_json() {
                if dry_run {
                    print(&serde_json::to_value(plan)?, format)?;
                    return Ok(());
                }
            } else {
                println!(
                    "will bootstrap SSH key for container `{}` user `{}`:",
                    plan.container, plan.user
                );
                for step in &plan.steps {
                    println!("  - {step}");
                }
                print_incus_ssh_skips(
                    &plan.skipped_unsafe,
                    &plan.unsupported_include,
                    &plan.skipped_excluded,
                    &plan.skipped_not_included,
                );
            }
            if dry_run {
                return Ok(());
            }
            require_incus_ssh_confirmation(&plan.container, plan.targets.len(), yes)?;
            let outcome = crate::dispatch::setup::incus::incus_ssh_bootstrap(&options)?;
            if format.is_json() {
                print(&serde_json::to_value(outcome)?, format)?;
            } else {
                println!(
                    "bootstrapped {} SSH targets for container `{}` ({} failed)",
                    outcome.authorized.len(),
                    outcome.container,
                    outcome.failed.len()
                );
                if outcome.config_installed {
                    println!("installed sanitized SSH config in container");
                }
                print_incus_ssh_skips(
                    &outcome.skipped_unsafe,
                    &outcome.unsupported_include,
                    &outcome.skipped_excluded,
                    &outcome.skipped_not_included,
                );
                for failure in &outcome.failed {
                    println!("  failed: {} - {}", failure.target, failure.error);
                }
            }
        }
        IncusSshCommand::Verify {
            container,
            user,
            ssh_config,
            key_path,
            include,
            exclude,
            fail_fast,
            continue_on_error: _,
            install_config,
            no_install_config,
            timeout_seconds,
        } => {
            let options = incus_ssh_options(IncusSshOptionInput {
                container,
                user,
                ssh_config,
                key_path,
                fail_fast,
                include,
                exclude,
                install_config,
                no_install_config,
                dry_run: false,
                timeout_seconds,
            });
            let outcome = crate::dispatch::setup::incus::incus_ssh_verify(&options)?;
            if format.is_json() {
                print(&serde_json::to_value(outcome)?, format)?;
            } else {
                println!(
                    "verified {} SSH targets for container `{}` ({} failed)",
                    outcome.verified.len(),
                    outcome.container,
                    outcome.failed.len()
                );
                print_incus_ssh_skips(
                    &outcome.skipped_unsafe,
                    &outcome.unsupported_include,
                    &outcome.skipped_excluded,
                    &outcome.skipped_not_included,
                );
                for failure in &outcome.failed {
                    println!("  failed: {} - {}", failure.target, failure.error);
                }
            }
        }
    }
    Ok(())
}

struct IncusSshOptionInput {
    container: String,
    user: String,
    ssh_config: Option<PathBuf>,
    key_path: String,
    fail_fast: bool,
    include: Vec<String>,
    exclude: Vec<String>,
    install_config: bool,
    no_install_config: bool,
    dry_run: bool,
    timeout_seconds: u64,
}

fn incus_ssh_options(
    input: IncusSshOptionInput,
) -> crate::dispatch::setup::incus::IncusSshBootstrapOptions {
    let IncusSshOptionInput {
        container,
        user,
        ssh_config,
        key_path,
        fail_fast,
        include,
        exclude,
        install_config,
        no_install_config,
        dry_run,
        timeout_seconds,
    } = input;
    let ssh_config = ssh_config.unwrap_or_else(default_ssh_config_path);
    let install_config =
        should_install_incus_ssh_config(install_config, no_install_config, &include, &exclude);
    crate::dispatch::setup::incus::IncusSshBootstrapOptions {
        container,
        user,
        ssh_config,
        key_path,
        dry_run,
        fail_fast,
        include,
        exclude,
        install_config,
        timeout_seconds,
    }
}

fn print_incus_ssh_skips(
    skipped_unsafe: &[String],
    unsupported_include: &[String],
    skipped_excluded: &[String],
    skipped_not_included: &[String],
) {
    for alias in skipped_unsafe {
        println!("  skipped unsafe SSH host alias: {alias}");
    }
    for include in unsupported_include {
        println!("  unsupported SSH Include ignored: {include}");
    }
    for alias in skipped_excluded {
        println!("  skipped excluded SSH host: {alias}");
    }
    for alias in skipped_not_included {
        println!("  skipped non-included SSH host: {alias}");
    }
}

async fn run_incus_backup_command(args: IncusBackupArgs, format: OutputFormat) -> Result<()> {
    match args.command {
        IncusBackupCommand::Validate { config } => {
            let entries = crate::dispatch::setup::incus::parse_backup_config(&config)?;
            if format.is_json() {
                print(&serde_json::to_value(&entries)?, format)?;
            } else {
                println!("validated {} backup config entries", entries.len());
            }
        }
        IncusBackupCommand::Apply {
            name,
            config,
            dry_run,
            yes,
        } => {
            if !dry_run {
                require_incus_backup_confirmation(&name, yes)?;
            }
            let outcome =
                crate::dispatch::setup::incus::apply_backup_config(&name, &config, dry_run)?;
            if format.is_json() {
                print(&serde_json::to_value(&outcome)?, format)?;
            } else if dry_run {
                println!(
                    "dry-run: would apply {} backup config entries to {}",
                    outcome.applied.len(),
                    outcome.container
                );
            } else {
                println!(
                    "applied {} backup config entries to {}",
                    outcome.applied.len(),
                    outcome.container
                );
            }
        }
    }
    Ok(())
}

fn default_ssh_config_path() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ssh")
        .join("config")
}

fn should_install_incus_ssh_config(
    install_config: bool,
    no_install_config: bool,
    include: &[String],
    exclude: &[String],
) -> bool {
    if install_config {
        return true;
    }
    if no_install_config {
        return false;
    }
    include.is_empty() && exclude.is_empty()
}

fn setup_skip_requested() -> bool {
    std::env::var("LABBY_SKIP_SETUP").as_deref() == Ok("1")
}

fn require_incus_ssh_confirmation(container: &str, target_count: usize, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    if !crate::cli::helpers::interactive_allowed() {
        return Err(crate::dispatch::error::ToolError::Sdk {
                sdk_kind: "confirmation_required".into(),
                message: "host incus ssh bootstrap requires --yes when interactive confirmation is disabled. Review the operation before confirming; no operation was executed.".into(),
            }.into());
    }
    eprintln!(
        "This will generate an SSH key in container `{container}` and update authorized_keys on {target_count} host(s)."
    );
    eprint!("Proceed? [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
        Ok(())
    } else {
        anyhow::bail!("host incus ssh bootstrap cancelled");
    }
}

fn require_incus_backup_confirmation(container: &str, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    if !crate::cli::helpers::interactive_allowed() {
        return Err(crate::dispatch::error::ToolError::Sdk {
                sdk_kind: "confirmation_required".into(),
                message: "host incus backup apply requires --yes when interactive confirmation is disabled. Review the operation before confirming; no operation was executed.".into(),
            }.into());
    }
    eprintln!("This will apply Incus snapshot policy config to container `{container}`.");
    eprint!("Proceed? [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
        Ok(())
    } else {
        anyhow::bail!("host incus backup apply cancelled");
    }
}

async fn run_host_service_command(args: HostServiceArgs, format: OutputFormat) -> Result<()> {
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
        } => {
            require_host_service_confirmation("install", yes)?;
            if install_self_flag {
                let source = std::env::current_exe()?;
                run_host_service_logged("host_service.install", format, || async move {
                    crate::dispatch::setup::host_service::install_self_transaction(&source).await
                })
                .await?;
                return Ok(());
            }
            run_host_service_logged(
                "host_service.install",
                format,
                crate::dispatch::setup::host_service::install,
            )
            .await?;
        }
        HostServiceCommand::Status => {
            run_host_service_logged(
                "host_service.status",
                format,
                crate::dispatch::setup::host_service::status,
            )
            .await?;
        }
        HostServiceCommand::Restart {
            install_self: install_self_flag,
            yes,
        } => {
            require_host_service_confirmation("restart", yes)?;
            if install_self_flag {
                let source = std::env::current_exe()?;
                run_host_service_logged("host_service.restart", format, || async move {
                    crate::dispatch::setup::host_service::install_self_transaction(&source).await
                })
                .await?;
                return Ok(());
            }
            run_host_service_logged(
                "host_service.restart",
                format,
                crate::dispatch::setup::host_service::restart,
            )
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
    Ok(())
}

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
    fn bare_setup_parses_as_default_incus_bootstrap() {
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
    fn parses_incusbackup_apply_subcommand() {
        let cli = crate::cli::Cli::try_parse_from([
            "labby",
            "host",
            "incus",
            "backup",
            "apply",
            "--name",
            "labby",
            "--config",
            ".config/incus/labby-backup.yaml",
            "--dry-run",
        ])
        .unwrap();
        let crate::cli::Command::Setup(args) = cli.command.into_operation() else {
            panic!("expected setup command");
        };
        let Some(SetupCommand::Incusbackup(IncusBackupArgs {
            command:
                IncusBackupCommand::Apply {
                    name,
                    config,
                    dry_run,
                    yes,
                },
        })) = args.command
        else {
            panic!("expected host incus backup apply subcommand");
        };
        assert_eq!(name, "labby");
        assert_eq!(config, PathBuf::from(".config/incus/labby-backup.yaml"));
        assert!(dry_run);
        assert!(!yes);
    }

    #[test]
    fn accepts_hidden_hyphenated_incus_backup_alias() {
        let cli = crate::cli::Cli::try_parse_from(["labby", "host", "incus", "backup", "validate"])
            .unwrap();
        let crate::cli::Command::Setup(args) = cli.command.into_operation() else {
            panic!("expected setup command");
        };
        assert!(matches!(
            args.command,
            Some(SetupCommand::Incusbackup(IncusBackupArgs {
                command: IncusBackupCommand::Validate { .. }
            }))
        ));
    }

    #[test]
    fn rejects_setup_incus_subcommand() {
        let err = crate::cli::Cli::try_parse_from(["labby", "setup", "incus"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidSubcommand);
    }

    #[test]
    fn parses_top_level_incus_setup_subcommand() {
        let cli = crate::cli::Cli::try_parse_from([
            "labby",
            "host",
            "incus",
            "setup",
            "--version",
            "v1.2.3",
            "--storage-driver",
            "dir",
            "--name",
            "labby-test",
            "--dry-run",
            "-y",
        ])
        .unwrap();
        let crate::cli::Command::Incus(args) = cli.command.into_operation() else {
            panic!("expected incus command");
        };
        let crate::cli::incus::IncusCommand::Setup(args) = args.command else {
            panic!("expected incus setup subcommand");
        };
        assert_eq!(args.version.as_deref(), Some("v1.2.3"));
        assert_eq!(args.storage_driver.as_deref(), Some("dir"));
        assert_eq!(args.name.as_deref(), Some("labby-test"));
        assert!(args.dry_run);
        assert!(args.yes);
    }

    #[test]
    fn incus_setup_defaults_to_latest_release() {
        let cli = crate::cli::Cli::try_parse_from(["labby", "host", "incus", "setup", "--dry-run"])
            .unwrap();
        let crate::cli::Command::Incus(args) = cli.command.into_operation() else {
            panic!("expected incus command");
        };
        let crate::cli::incus::IncusCommand::Setup(args) = args.command else {
            panic!("expected incus setup subcommand");
        };
        assert_eq!(args.version.as_deref(), Some("latest"));
    }

    #[test]
    fn rejects_hyphenated_incus_bootstrap_subcommand() {
        let err =
            crate::cli::Cli::try_parse_from(["labby", "setup", "incus-bootstrap"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidSubcommand);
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
                },
            ),
            ("status", None, HostServiceCommand::Status),
            (
                "restart",
                Some("-y"),
                HostServiceCommand::Restart {
                    install_self: false,
                    yes: true,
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
                },
            ),
            (
                "restart",
                HostServiceCommand::Restart {
                    install_self: true,
                    yes: true,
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
            },
            HostServiceCommand::Restart {
                install_self: false,
                yes: false,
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
