//! Operator command groups. These adapters reuse the established operation handlers.

use super::{login, oauth, setup, update};
use clap::{Args, Subcommand};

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
    /// Sign in to the Labby you name.
    Login(login::LoginArgs),
    /// Show your saved sign-in without contacting the server.
    Status,
    /// Sign out on this machine only, for this address.
    Logout,
    /// Make, send or recover the first key for a new Labby.
    Bootstrap(setup::AccessBootstrapArgs),
    /// Approve a link between an owner and their login, while Labby is stopped.
    Owner {
        #[command(subcommand)]
        command: OwnerCommand,
    },
    /// Move people to another login while Labby is stopped.
    Identity {
        #[command(subcommand)]
        command: IdentityCommand,
    },
    /// Run sign-in helpers, and manage the list of them.
    Relay(oauth::OauthArgs),
    /// Manage your Claude and Codex accounts for agent sessions on the selected server.
    #[cfg(feature = "gateway")]
    Account(super::agent_accounts::AccountArgs),
    /// Manage a sign-in that several servers share.
    #[cfg(feature = "gateway")]
    Provider {
        #[command(subcommand)]
        command: ProviderCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum OwnerCommand {
    /// Approve the file that links a login to an owner. This does not sign anyone in.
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
    /// Manage the Google sign-in that servers share.
    Google {
        #[command(subcommand)]
        command: GoogleCommand,
    },
}

#[cfg(feature = "gateway")]
#[derive(Debug, Subcommand)]
pub enum GoogleCommand {
    /// Take back the shared sign-in and everything that depends on it. Needs --confirm.
    Revoke(super::gateway::GatewayOauthRevokeArgs),
}

impl AuthArgs {
    pub fn operation(self) -> super::Command {
        match self.command {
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
    /// Install this program for your user.
    Install,
    /// Update Labby on this machine.
    Update(HostUpdateArgs),
    /// Manage Labby's service on this machine.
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
    /// Manage the daily updates on macOS.
    Auto(AutoUpdateArgs),
}

#[derive(Debug, Args)]
pub struct AutoUpdateArgs {
    /// Which releases to follow for updates.
    #[arg(long, value_enum, global = true)]
    pub channel: Option<crate::self_update::UpdateChannel>,
    #[command(subcommand)]
    pub command: AutoUpdateCommand,
    /// Show the change without making it.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Subcommand)]
pub enum AutoUpdateCommand {
    /// Turn on daily updates.
    Enable,
    /// Turn off daily updates.
    Disable,
    /// Show when updates run.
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
    /// Show this machine's settings as saved, with secrets hidden.
    Show,
    /// Check this machine's settings without changing or starting anything.
    Check,
    /// Manage the draft of the setup.
    Draft(setup::DraftArgs),
    /// Set the usual choices for the short-lived proxy.
    Proxy {
        #[command(subcommand)]
        command: ProxyConfigCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProxyConfigCommand {
    /// Set the proxy's usual choices; --dry-run only shows the changes.
    Set(setup::SetupProxyArgs),
}

impl ConfigArgs {
    pub fn operation(self) -> super::Command {
        setup_action(match self.command {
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
