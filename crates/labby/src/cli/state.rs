use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Subcommand};
use dialoguer::Confirm;
use serde::Serialize;

use crate::cli::helpers::interactive_allowed;
use crate::dispatch::error::ToolError;
use crate::durable_state::RestorePreview;
use crate::output::{OutputFormat, print, write_line};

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
    /// Update the people and teams data while Labby is stopped.
    Access(StateAccessArgs),
    /// Make a signed backup with LABBY_RECOVERY_KEY_PATH.
    Export {
        #[arg(long)]
        output: PathBuf,
    },
    /// Check that a backup is complete, unchanged and fits this Labby.
    Verify {
        #[arg(long)]
        bundle: PathBuf,
    },
    /// Restore a signed backup with LABBY_RECOVERY_KEY_PATH, while Labby is stopped.
    ///
    /// This replaces Labby's files with the backup's, and removes files that the backup does not
    /// have. Make a backup of what you have now first if you may need it. It shows what will be
    /// removed and asks you first; use `-y` / `--yes` when there is no terminal to ask in.
    Restore {
        #[arg(long)]
        bundle: PathBuf,
        /// Do not ask before doing this.
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },
}

#[derive(Debug, Args)]
pub struct StateAccessArgs {
    #[command(subcommand)]
    pub command: StateAccessCommand,
}

#[derive(Debug, Subcommand)]
pub enum StateAccessCommand {
    /// Update the people and teams data while Labby is stopped, after checking the proof file.
    Migrate,
}

#[derive(Serialize)]
struct StateOutcome {
    operation: &'static str,
    committed: bool,
    entries_verified: usize,
    manifest_version: u32,
    maintenance_warning: Option<String>,
    /// Files removed because the backup does not hold them. Restore only.
    #[serde(skip_serializing_if = "Option::is_none")]
    entries_removed: Option<usize>,
    /// An earlier interrupted restore was undone first.
    undid_interrupted_restore: bool,
}

const UNDID_INTERRUPTED_RESTORE: &str = "An earlier restore had been interrupted. It was undone first, so the installation's files went back to what they were before it.";

/// Ask before a restore changes anything, naming what will be removed.
#[allow(clippy::print_stderr)]
fn confirm_restore(preview: &RestorePreview, yes: bool) -> Result<()> {
    if yes {
        return Ok(());
    }
    let effect = restore_effect(preview);
    if !interactive_allowed() {
        return Err(ToolError::Sdk {
            sdk_kind: "confirmation_required".to_string(),
            message: format!(
                "Nothing was restored, because there is no terminal to ask you in. {effect} Make a backup of what you have now first if you may need it, then add --yes."
            ),
        }
        .into());
    }
    if preview.undid_interrupted_restore {
        eprintln!("{UNDID_INTERRUPTED_RESTORE}");
    }
    eprintln!("{effect} Export the current state first if you may need it.");
    let confirmed = Confirm::new()
        .with_prompt("Restore this backup?")
        .default(false)
        .interact()
        .map_err(|error| anyhow::anyhow!("failed to read confirmation: {error}"))?;
    anyhow::ensure!(confirmed, "aborted by user; nothing was restored");
    Ok(())
}

fn restore_effect(preview: &RestorePreview) -> String {
    let replaced = format!(
        "This restore replaces {} live file(s) with the backup's copy",
        preview.replaced
    );
    if preview.removed.is_empty() {
        return format!("{replaced}.");
    }
    format!(
        "{replaced} and removes {} that the backup does not hold: {}.",
        preview.removed.len(),
        crate::durable_state::list_paths(&preview.removed)
    )
}

#[allow(clippy::print_stdout, clippy::print_stderr)]
pub async fn run(args: StateArgs, format: OutputFormat) -> Result<ExitCode> {
    let mut entries_removed = None;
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
        StateCommand::Restore { bundle, yes } => {
            let outcome = crate::durable_state::restore_bundle(&bundle, &mut |preview| {
                confirm_restore(preview, yes)
            })?;
            undid_interrupted_restore = outcome.undid_interrupted_restore;
            entries_removed = Some(outcome.removed);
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
        entries_removed,
        undid_interrupted_restore,
    };
    if format.is_json() {
        print(&outcome, format)?;
    } else {
        if undid_interrupted_restore {
            eprintln!("{UNDID_INTERRUPTED_RESTORE}");
        }
        if let Some(removed) = outcome.entries_removed {
            write_line(format_args!(
                "Restored {} entries and removed {removed} file(s) the backup does not hold (manifest v{})",
                outcome.entries_verified, outcome.manifest_version
            ))?;
        } else {
            write_line(format_args!(
                "{} entries checked (manifest v{})",
                outcome.entries_verified, outcome.manifest_version
            ))?;
        }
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
