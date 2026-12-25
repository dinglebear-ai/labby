use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde::Serialize;

use crate::output::{OutputFormat, print};

#[derive(Debug, Args)]
pub struct StateArgs {
    #[command(subcommand)]
    pub command: StateCommand,
}

#[derive(Debug, Subcommand)]
pub enum StateCommand {
    /// Migrate an existing AccessStore offline using LABBY_ACCESS_MIGRATION_EVIDENCE.
    #[command(skip)]
    MigrateAccess,
    /// Manage offline access-store migrations.
    Access(StateAccessArgs),
    /// Export an authenticated disaster-recovery bundle using LABBY_RECOVERY_KEY_PATH.
    Export {
        #[arg(long)]
        output: PathBuf,
    },
    /// Verify a bundle's HMAC, schema, compatibility, paths, sizes, and digests.
    Verify {
        #[arg(long)]
        bundle: PathBuf,
    },
    /// Restore an authenticated bundle offline using LABBY_RECOVERY_KEY_PATH.
    Restore {
        #[arg(long)]
        bundle: PathBuf,
    },
}

#[derive(Debug, Args)]
pub struct StateAccessArgs {
    #[command(subcommand)]
    pub command: StateAccessCommand,
}

#[derive(Debug, Subcommand)]
pub enum StateAccessCommand {
    /// Migrate the access store offline using verified migration evidence.
    Migrate,
}

#[derive(Serialize)]
struct StateOutcome {
    operation: &'static str,
    committed: bool,
    entries_verified: usize,
    manifest_version: u32,
    maintenance_warning: Option<String>,
    /// An earlier interrupted restore was undone first.
    undid_interrupted_restore: bool,
}

const UNDID_INTERRUPTED_RESTORE: &str = "An earlier restore had been interrupted. It was undone first, so the installation's files went back to what they were before it.";

#[allow(clippy::print_stdout, clippy::print_stderr)]
pub async fn run(args: StateArgs, format: OutputFormat) -> Result<ExitCode> {
    let mut undid_interrupted_restore = false;
    let (operation, committed, manifest, maintenance_warning) = match args.command {
        StateCommand::MigrateAccess
        | StateCommand::Access(StateAccessArgs {
            command: StateAccessCommand::Migrate,
        }) => {
            let paths = crate::installation::InstallationPaths::resolve()?;
            let outcome = crate::access::offline_migration::migrate(
                &paths,
                crate::access::MigrationEvidenceSource::Environment,
            )
            .await?;
            print(&outcome, format)?;
            return Ok(ExitCode::SUCCESS);
        }
        StateCommand::Export { output } => {
            let outcome = crate::durable_state::export_bundle(&output)?;
            undid_interrupted_restore = outcome.undid_interrupted_restore;
            ("export", true, outcome.manifest, None)
        }
        StateCommand::Verify { bundle } => (
            "verify",
            false,
            crate::durable_state::verify_bundle(&bundle)?,
            None,
        ),
        StateCommand::Restore { bundle } => {
            let outcome = crate::durable_state::restore_bundle(&bundle)?;
            undid_interrupted_restore = outcome.undid_interrupted_restore;
            (
                "restore",
                true,
                outcome.manifest,
                outcome.maintenance_warning,
            )
        }
    };
    let outcome = StateOutcome {
        operation,
        committed,
        entries_verified: manifest.entries.len(),
        manifest_version: manifest.manifest_version,
        maintenance_warning,
        undid_interrupted_restore,
    };
    if format.is_json() {
        print(&outcome, format)?;
    } else {
        if undid_interrupted_restore {
            eprintln!("{UNDID_INTERRUPTED_RESTORE}");
        }
        println!(
            "{} durable-state entries verified (manifest v{})",
            outcome.entries_verified, outcome.manifest_version
        );
        if outcome.maintenance_warning.is_some() {
            eprintln!("restore committed with a maintenance warning; use --json for details");
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn migrate_access_is_an_explicit_offline_cli_operation() {
        let cli =
            crate::cli::Cli::try_parse_from(["labby", "--json", "state", "access", "migrate"])
                .unwrap();
        assert!(cli.json);
        assert!(matches!(
            cli.command.into_operation(),
            crate::cli::Command::State(StateArgs {
                command: StateCommand::MigrateAccess
            })
        ));
    }
}
