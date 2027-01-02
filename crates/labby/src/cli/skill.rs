//! Local skill reads and daemon-backed source policy are separate operations.

use clap::{Args, Subcommand};

#[derive(Debug, Args)]
pub struct SkillArgs {
    #[command(subcommand)]
    pub command: SkillCommand,
}

#[derive(Debug, Subcommand)]
pub enum SkillCommand {
    #[cfg(feature = "skills")]
    #[command(flatten)]
    Local(super::skills::SkillsCommand),
    /// Choose which servers' skills to trust and share.
    #[cfg(feature = "gateway")]
    Source(SourceArgs),
}

#[cfg(feature = "gateway")]
#[derive(Debug, Args)]
pub struct SourceArgs {
    #[command(subcommand)]
    pub command: SourceCommand,
}

#[cfg(feature = "gateway")]
#[derive(Debug, Subcommand)]
pub enum SourceCommand {
    /// Show which servers have skills, and which are trusted, checked and shared.
    List(super::gateway::GatewaySkillsListArgs),
    /// Trust the skills of a server.
    Trust(super::gateway::GatewaySkillsTrustArgs),
    /// Stop trusting the skills of a server.
    Untrust(super::gateway::GatewaySkillsUpstreamArgs),
    /// Choose which skills of a trusted server to share.
    Exposure {
        #[command(subcommand)]
        command: ExposureCommand,
    },
}

#[cfg(feature = "gateway")]
#[derive(Debug, Subcommand)]
pub enum ExposureCommand {
    /// Replace the list of shared skills.
    Set(super::gateway::GatewaySkillsExposeArgs),
    /// Drop the list, so that every checked skill of this server is shared.
    Clear(super::gateway::GatewaySkillsUpstreamArgs),
}

impl SkillArgs {
    pub fn operation(self) -> super::Command {
        match self.command {
            #[cfg(feature = "skills")]
            SkillCommand::Local(command) => {
                super::Command::Skills(super::skills::SkillsArgs { command })
            }
            #[cfg(feature = "gateway")]
            SkillCommand::Source(args) => {
                use super::gateway::*;
                let command = match args.command {
                    SourceCommand::List(args) => GatewaySkillsCommand::List(args),
                    SourceCommand::Trust(args) => GatewaySkillsCommand::Trust(args),
                    SourceCommand::Untrust(args) => GatewaySkillsCommand::Untrust(args),
                    SourceCommand::Exposure {
                        command: ExposureCommand::Set(args),
                    } => GatewaySkillsCommand::Expose(args),
                    SourceCommand::Exposure {
                        command: ExposureCommand::Clear(args),
                    } => GatewaySkillsCommand::ExposeAll(args),
                };
                super::Command::Gateway(GatewayArgs {
                    command: GatewayCommand::Skills(GatewaySkillsArgs { command }),
                })
            }
        }
    }
}
