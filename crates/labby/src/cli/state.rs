use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Args, Subcommand};
use dialoguer::Confirm;
use serde::Serialize;
use serde_json::json;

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
    /// List backups, their restore instructions and any pending request.
    List,
    /// Prepare a private backup folder and create a recovery key if needed.
    Prepare {
        #[arg(long)]
        folder: Option<String>,
    },
    /// Make a backup at the next gateway start.
    Request,
    /// Withdraw a pending backup request.
    Cancel,
    /// Verify a named backup from the list.
    Check { name: String },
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
    ///
    /// Destructive: replaces the installation's files with the backup's and
    /// removes files the backup does not hold. Export the current state first
    /// if you may need it. Requires `-y` / `--yes` when stdin is not a TTY;
    /// otherwise shows what will be removed and prompts for confirmation.
    Restore {
        #[arg(long)]
        bundle: PathBuf,
        /// Skip confirmation for this destructive action.
        #[arg(short = 'y', long, alias = "no-confirm")]
        yes: bool,
    },
}

impl StateCommand {
    pub(crate) fn offline(&self) -> bool {
        matches!(
            self,
            Self::MigrateAccess
                | Self::Access(_)
                | Self::Export { .. }
                | Self::Verify { .. }
                | Self::Restore { .. }
        )
    }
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
                "Nothing was restored because interactive confirmation is disabled. {effect} Export the current state first if you may need it, then pass --yes to confirm."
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
pub async fn run(
    args: StateArgs,
    config: &crate::config::LabConfig,
    format: OutputFormat,
) -> Result<ExitCode> {
    let backups = |action, params| super::setup::settings(action, params, config, format);
    let mut entries_removed = None;
    let mut undid_interrupted_restore = false;
    let (operation, committed, manifest, maintenance_warning) = match args.command {
        StateCommand::List => return backups("backups.list", json!({})).await,
        StateCommand::Prepare { folder } => {
            return backups(
                "backups.prepare",
                folder.map_or_else(|| json!({}), |folder| json!({"folder":folder})),
            )
            .await;
        }
        StateCommand::Request => return backups("backups.request", json!({})).await,
        StateCommand::Cancel => return backups("backups.cancel", json!({})).await,
        StateCommand::Check { name } => {
            return backups("backups.check", json!({"name":name})).await;
        }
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
                "Restored {} durable-state entries and removed {removed} file(s) the backup does not hold (manifest v{})",
                outcome.entries_verified, outcome.manifest_version
            ))?;
        } else {
            write_line(format_args!(
                "{} durable-state entries verified (manifest v{})",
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
