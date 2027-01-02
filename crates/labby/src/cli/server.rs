//! Resource-oriented adapters for the existing gateway operation handlers.

use super::gateway::*;
use clap::{Args, Subcommand};

#[derive(Debug, Args)]
pub struct ServerArgs {
    #[command(subcommand)]
    pub command: ServerCommand,
}

#[derive(Debug, Subcommand)]
pub enum ServerCommand {
    /// List your servers and how they are doing.
    List,
    /// Show one server.
    Get(GatewayGetArgs),
    /// Add a server and connect to it.
    Add(GatewayAddArgs),
    /// Change only the settings you give for a server.
    Set(GatewayUpdateArgs),
    /// Remove a server and disconnect it.
    Remove(GatewayRemoveArgs),
    /// Try a server without changing anything.
    Test(GatewayTestArgs),
    /// Show how every server is doing, what it offers, and leftover processes.
    Status,
    /// Turn on a server.
    Enable(super::server_lifecycle::ToggleArgs),
    /// Turn off a server, and clean up its processes if you want.
    Disable(super::server_lifecycle::ToggleArgs),
    /// Connect again to a server and clean up what ran before.
    Restart(super::server_lifecycle::RestartArgs),
    /// Show or clean up the processes of one server.
    Cleanup(GatewayMcpCleanupArgs),
    /// Sign in to one server. This is not your Labby account.
    Auth(ServerAuthArgs),
    /// Find servers set up in your editors, without adding them.
    Discover(GatewayDiscoverArgs),
    /// Add the servers that were found. They start turned off.
    Import(GatewayImportArgs),
    /// Approve or reject servers that were found.
    Pending(GatewayPendingArgs),
}

#[derive(Debug, Args)]
pub struct ServerAuthArgs {
    #[command(subcommand)]
    pub command: ServerAuthCommand,
}

#[derive(Debug, Subcommand)]
pub enum ServerAuthCommand {
    /// Start signing in to the server, and open its page unless --no-browser is set.
    Login(ServerLoginArgs),
    /// Show the shared sign-in of one server.
    Status(GatewayGetArgs),
    /// Remove the sign-in of one server. To take back a shared one, use auth provider.
    Logout(GatewayGetArgs),
}

#[derive(Debug, Args)]
pub struct ServerLoginArgs {
    pub name: String,
    /// Print the sign-in link instead of opening a browser.
    #[arg(long)]
    pub no_browser: bool,
    /// Wait until the sign-in is done.
    #[arg(long)]
    pub wait: bool,
    /// How long to wait for the sign-in, such as 120s or 2m.
    #[arg(long = "timeout", default_value = "120s", value_parser = crate::cli::duration::seconds)]
    pub wait_timeout_secs: u64,
}

impl ServerArgs {
    pub fn operation(self) -> GatewayCommand {
        let lifecycle = |command| GatewayCommand::Mcp(GatewayMcpArgs { command });
        match self.command {
            ServerCommand::List => GatewayCommand::List,
            ServerCommand::Get(args) => GatewayCommand::Get(args),
            ServerCommand::Add(args) => GatewayCommand::Add(args),
            ServerCommand::Set(args) => GatewayCommand::Update(args),
            ServerCommand::Remove(args) => GatewayCommand::Remove(args),
            ServerCommand::Test(args) => GatewayCommand::Test(args),
            ServerCommand::Status => lifecycle(GatewayMcpCommand::List),
            ServerCommand::Enable(args) => {
                GatewayCommand::Lifecycle(super::server_lifecycle::Request::Enable(args))
            }
            ServerCommand::Disable(args) => {
                GatewayCommand::Lifecycle(super::server_lifecycle::Request::Disable(args))
            }
            ServerCommand::Restart(args) => {
                GatewayCommand::Lifecycle(super::server_lifecycle::Request::Restart(args))
            }
            ServerCommand::Cleanup(args) => lifecycle(GatewayMcpCommand::Cleanup(args)),
            ServerCommand::Discover(args) => GatewayCommand::Discover(args),
            ServerCommand::Import(args) => GatewayCommand::Import(args),
            ServerCommand::Pending(args) => GatewayCommand::Pending(args),
            ServerCommand::Auth(args) => {
                let command = match args.command {
                    ServerAuthCommand::Login(args) => {
                        let no_browser = args.no_browser;
                        let args = GatewayOauthUpstreamArgs {
                            name: args.name,
                            open: !no_browser,
                            wait: args.wait,
                            wait_timeout_secs: args.wait_timeout_secs,
                        };
                        if no_browser {
                            GatewayMcpAuthCommand::Start(args)
                        } else {
                            GatewayMcpAuthCommand::Open(args)
                        }
                    }
                    ServerAuthCommand::Status(args) => {
                        GatewayMcpAuthCommand::Status(auth_name(args))
                    }
                    ServerAuthCommand::Logout(args) => {
                        GatewayMcpAuthCommand::Clear(auth_name(args))
                    }
                };
                lifecycle(GatewayMcpCommand::Auth(GatewayMcpAuthArgs { command }))
            }
        }
    }
}

fn auth_name(args: GatewayGetArgs) -> GatewayOauthUpstreamArgs {
    GatewayOauthUpstreamArgs {
        name: args.name,
        open: false,
        wait: false,
        wait_timeout_secs: 120,
    }
}

#[derive(Debug, Args)]
pub struct CodeArgs {
    #[command(subcommand)]
    pub command: CodeCommand,
}

#[derive(Debug, Subcommand)]
pub enum CodeCommand {
    #[command(flatten)]
    Core(GatewayCodeCommand),
    /// Look at hints about servers, and approve them.
    Hints(HintArgs),
}

impl CodeArgs {
    pub fn operation(self) -> GatewayCommand {
        match self.command {
            CodeCommand::Core(command) => GatewayCommand::Code(GatewayCodeArgs { command }),
            CodeCommand::Hints(args) => GatewayCommand::Enrich(match args.command {
                HintCommand::Preview(args) => args,
                HintCommand::Apply(args) => GatewayEnrichArgs {
                    command: Some(GatewayEnrichCommand::Apply(args)),
                    upstreams: Vec::new(),
                    all: false,
                    provider: "deterministic".to_string(),
                    max_upstreams: None,
                    timeout_ms: None,
                    yes: false,
                },
            }),
        }
    }
}

#[derive(Debug, Args)]
pub struct HintArgs {
    #[command(subcommand)]
    pub command: HintCommand,
}

#[derive(Debug, Subcommand)]
pub enum HintCommand {
    /// Suggest hints and look at them before you use them.
    Preview(GatewayEnrichArgs),
    /// Use a hint that you approved, exactly as you saw it.
    Apply(GatewayEnrichApplyArgs),
}
