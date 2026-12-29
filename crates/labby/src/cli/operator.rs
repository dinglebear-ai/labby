//! Operator command groups. These adapters reuse the established operation handlers.

use super::{login, oauth, setup, update};
use clap::{Args, Subcommand};
use serde_json::json;

fn setup_action(command: setup::SetupCommand) -> super::Command {
    super::Command::Setup(setup::SetupArgs {
        command: Some(command),
        ..Default::default()
    })
}

/// Operator authentication, separate from individual upstream credentials.
#[derive(Debug, Args)]
pub struct AuthArgs {
    #[command(subcommand)]
    pub command: AuthCommand,
}

#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Show configured sign-in providers and callback warnings.
    Providers,
    /// List credential owners, uses and expiry without showing values.
    Credentials,
    /// Sign in to an explicitly selected Labby server.
    Login(login::LoginArgs),
    /// Inspect the saved OAuth session without refreshing credentials or contacting the server.
    Status,
    /// Remove only the local OAuth session for the selected destination.
    Logout,
    /// Prepare, consume, or recover the existing credential bootstrap workflow.
    Bootstrap(setup::AccessBootstrapArgs),
    /// Approve an existing owner identity link while the gateway is stopped.
    Owner {
        #[command(subcommand)]
        command: OwnerCommand,
    },
    /// Move people to another login while the gateway is stopped.
    Identity {
        #[command(subcommand)]
        command: IdentityCommand,
    },
    /// Operate OAuth callback relays and their registry.
    Relay(oauth::OauthArgs),
    /// Manage your Claude and Codex accounts for agent sessions on the selected server.
    #[cfg(feature = "gateway")]
    Account(super::agent_accounts::AccountArgs),
    /// Manage credentials shared across upstreams and dependent grants.
    #[cfg(feature = "gateway")]
    Provider {
        #[command(subcommand)]
        command: ProviderCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum OwnerCommand {
    /// Approve the protected identity-link manifest. Does not perform a login.
    Link(setup::OwnerLinkPrepareArgs),
}

#[derive(Debug, Subcommand)]
pub enum IdentityCommand {
    /// Let everyone keep their account at the login the settings now select.
    ///
    /// Run it with the gateway stopped, after changing the login settings and
    /// before starting again. It shows who would move; --confirm approves it
    /// and, if the login changes, signs everyone out. Each person is then
    /// recognized once, by the address the new login verified, within 30 days.
    Move(setup::IdentityMoveArgs),
}

#[cfg(feature = "gateway")]
#[derive(Debug, Subcommand)]
pub enum ProviderCommand {
    /// Manage the central Google provider credential.
    Google {
        #[command(subcommand)]
        command: GoogleCommand,
    },
}

#[cfg(feature = "gateway")]
#[derive(Debug, Subcommand)]
pub enum GoogleCommand {
    /// Revoke the central credential AND every dependent Labby grant. Requires --confirm.
    Revoke(super::gateway::GatewayOauthRevokeArgs),
}

impl AuthArgs {
    pub fn operation(self) -> super::Command {
        match self.command {
            AuthCommand::Providers => super::Command::Settings("sign_in.providers", json!({})),
            AuthCommand::Credentials => super::Command::Settings("credentials.list", json!({})),
            AuthCommand::Login(args) => super::Command::Login(args),
            AuthCommand::Status => super::Command::Session(super::session::Operation::Status),
            AuthCommand::Logout => super::Command::Session(super::session::Operation::Logout),
            AuthCommand::Bootstrap(args) => {
                setup_action(setup::SetupCommand::AccessBootstrap(args))
            }
            AuthCommand::Owner {
                command: OwnerCommand::Link(args),
            } => setup_action(setup::SetupCommand::OwnerLinkPrepare(args)),
            AuthCommand::Identity {
                command: IdentityCommand::Move(args),
            } => setup_action(setup::SetupCommand::IdentityMove(args)),
            AuthCommand::Relay(args) => super::Command::Oauth(args),
            #[cfg(feature = "gateway")]
            AuthCommand::Account(args) => super::Command::AgentAccounts(args),
            #[cfg(feature = "gateway")]
            AuthCommand::Provider {
                command:
                    ProviderCommand::Google {
                        command: GoogleCommand::Revoke(args),
                    },
            } => {
                use super::gateway::*;
                super::Command::Gateway(GatewayArgs {
                    command: GatewayCommand::Mcp(GatewayMcpArgs {
                        command: GatewayMcpCommand::Auth(GatewayMcpAuthArgs {
                            command: GatewayMcpAuthCommand::RevokeGoogle(args),
                        }),
                    }),
                })
            }
        }
    }
}

#[derive(Debug, Args)]
pub struct HostArgs {
    #[command(subcommand)]
    pub command: HostCommand,
}

#[derive(Debug, Subcommand)]
pub enum HostCommand {
    /// Install this binary into the current user's executable directory.
    Install,
    /// Update the host binary.
    Update(HostUpdateArgs),
    /// Manage the host system service.
    Service(setup::HostServiceArgs),
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct HostUpdateArgs {
    #[command(flatten)]
    pub options: update::UpdateArgs,
    #[command(subcommand)]
    pub command: Option<HostUpdateCommand>,
}

#[derive(Debug, Subcommand)]
pub enum HostUpdateCommand {
    /// Manage the daily native macOS update schedule.
    Auto(AutoUpdateArgs),
}

#[derive(Debug, Args)]
pub struct AutoUpdateArgs {
    /// Release stream to retain for scheduled and service updates.
    #[arg(long, value_enum, global = true)]
    pub channel: Option<crate::self_update::UpdateChannel>,
    #[command(subcommand)]
    pub command: AutoUpdateCommand,
    /// Preview the schedule change without installing or changing it.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Subcommand)]
pub enum AutoUpdateCommand {
    /// Enable daily native updates.
    Enable,
    /// Disable daily native updates.
    Disable,
    /// Report the native update schedule.
    Status,
}

impl HostArgs {
    pub fn operation(self) -> super::Command {
        match self.command {
            HostCommand::Install => setup_action(setup::SetupCommand::Install),
            HostCommand::Service(args) => setup_action(setup::SetupCommand::HostService(args)),
            HostCommand::Update(mut args) => {
                if let Some(HostUpdateCommand::Auto(auto)) = args.command {
                    args.options.auto_update = Some(
                        match auto.command {
                            AutoUpdateCommand::Enable => "enable",
                            AutoUpdateCommand::Disable => "disable",
                            AutoUpdateCommand::Status => "status",
                        }
                        .to_string(),
                    );
                    args.options.dry_run = auto.dry_run;
                    args.options.channel = auto.channel;
                }
                super::Command::Update(args.options)
            }
        }
    }
}

#[derive(Debug, Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub command: ConfigCommand,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// List live choices for a setting, optionally narrowed by a query.
    Choices { key: String, query: Option<String> },
    /// Try a non-secret value without saving. Use JSON for numbers, lists, booleans or null.
    Try { key: String, value: String },
    /// Browse folders on the gateway host.
    Folders { path: Option<String> },
    /// Show the redacted host configuration snapshot without applying environment overrides.
    Show,
    /// Validate the host configuration without changing files or starting services.
    Check,
    /// Manage the local setup draft.
    Draft(setup::DraftArgs),
    /// Configure defaults for the ephemeral MCP proxy.
    Proxy {
        #[command(subcommand)]
        command: ProxyConfigCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProxyConfigCommand {
    /// Set proxy defaults; --dry-run previews the changes.
    Set(setup::SetupProxyArgs),
}

impl ConfigArgs {
    pub fn operation(self) -> super::Command {
        setup_action(match self.command {
            ConfigCommand::Choices { key, query } => {
                return super::Command::Settings(
                    "settings.suggest",
                    query.map_or_else(
                        || json!({"key":key}),
                        |query| json!({"key":key,"query":query}),
                    ),
                );
            }
            ConfigCommand::Try { key, value } => {
                let value =
                    serde_json::from_str(&value).unwrap_or(serde_json::Value::String(value));
                return super::Command::Settings(
                    "settings.check",
                    json!({"key":key,"value":value}),
                );
            }
            ConfigCommand::Folders { path } => {
                return super::Command::Settings(
                    "settings.folders",
                    path.map_or_else(|| json!({}), |path| json!({"path":path})),
                );
            }
            ConfigCommand::Show => {
                return super::Command::ConfigInspect(super::config_inspect::Operation::Show);
            }
            ConfigCommand::Check => {
                return super::Command::ConfigInspect(super::config_inspect::Operation::Check);
            }
            ConfigCommand::Draft(args) => setup::SetupCommand::Draft(args),
            ConfigCommand::Proxy {
                command: ProxyConfigCommand::Set(args),
            } => setup::SetupCommand::Proxy(args),
        })
    }
}
