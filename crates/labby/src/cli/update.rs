//! `labby host update` — install the latest release on this host.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::Args;

use crate::output::{OutputFormat, print, write_line};

#[derive(Debug, Args, Clone)]
pub struct UpdateArgs {
    /// Release channel. Defaults to the one saved with the installation, or stable for a new one.
    #[arg(long, value_enum)]
    pub channel: Option<crate::self_update::UpdateChannel>,
    /// Install a newer selected-channel release on this host only (macOS Apple Silicon).
    #[arg(long, conflicts_with_all = ["auto_update", "version", "install_dir"])]
    pub automatic: bool,
    /// Enable, disable, or inspect daily native macOS updates.
    #[arg(long, value_parser = ["enable", "disable", "status"], conflicts_with_all = ["automatic", "version", "install_dir"])]
    pub auto_update: Option<String>,
    /// Release tag to install. Defaults to the latest selected-channel release with a Labby binary asset.
    #[arg(long, default_value = "latest")]
    pub version: String,
    /// Install directory for the host binary.
    #[arg(long)]
    pub install_dir: Option<PathBuf>,
    /// Stage a verified release separately, without replacing or restarting the running gateway.
    #[arg(long, conflicts_with_all = ["automatic", "auto_update", "dry_run", "rolling"])]
    pub stage: bool,
    /// Stage and request reversible local update preparation. Unsupported or unverified work defers activation.
    #[arg(long, conflicts_with_all = ["automatic", "auto_update", "dry_run", "stage"])]
    pub rolling: bool,
    /// Explicitly permit a verified single-master handoff when all required proofs are available.
    #[arg(long, requires = "rolling")]
    pub activate: bool,
    /// Internal read-only release capability probe, isolated by the update controller.
    #[arg(long, hide = true, conflicts_with_all = ["automatic", "auto_update", "stage", "rolling", "activate", "dry_run", "install_dir"])]
    pub rolling_capabilities: bool,
    /// Look up the release and print what would be installed, without installing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, serde::Serialize)]
struct UpdateOutcome {
    channel: crate::self_update::UpdateChannel,
    /// The requested release, which can be `latest`.
    version: String,
    /// The published release that a preview found for `version`.
    #[serde(skip_serializing_if = "Option::is_none")]
    release: Option<String>,
    previous_version: Option<String>,
    installed_version: Option<String>,
    install_dir: PathBuf,
    binary: PathBuf,
    dry_run: bool,
    installed: bool,
}

pub async fn run(args: UpdateArgs, format: OutputFormat) -> Result<ExitCode> {
    run_with_lookup(args, format, crate::self_update::published_release).await
}

async fn run_with_lookup(
    args: UpdateArgs,
    format: OutputFormat,
    lookup: impl AsyncFnOnce(&str, crate::self_update::UpdateChannel) -> Result<String>,
) -> Result<ExitCode> {
    if cfg!(windows) {
        anyhow::bail!(
            "labby host update is not supported on Windows; close Labby and rerun the verified PowerShell installer described at https://github.com/dinglebear-ai/labby#quick-start to update labby.exe"
        );
    }
    if args.rolling_capabilities {
        print(
            &serde_json::to_value(crate::self_update::rolling::local_capability())?,
            format,
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(action) = &args.auto_update {
        let outcome = crate::self_update::schedule(action, args.dry_run, args.channel)?;
        print(&outcome, format)?;
        return Ok(ExitCode::SUCCESS);
    }
    if args.automatic {
        let outcome =
            crate::self_update::automatic(&std::env::current_exe()?, args.dry_run, args.channel)
                .await?;
        print(&outcome, format)?;
        return Ok(ExitCode::SUCCESS);
    }
    let install_dir = resolve_install_dir(args.install_dir.as_ref())?;
    let channel = crate::self_update::requested_channel(&install_dir, args.channel)?;
    crate::self_update::validate_requested_release(&args.version, channel)?;
    let binary = install_dir.join("labby");

    if args.rolling {
        let preparation = crate::self_update::rolling::prepare(
            &install_dir,
            &args.version,
            args.channel,
            args.activate,
        )
        .await?;
        if format.is_json() {
            print(&serde_json::to_value(&preparation)?, format)?;
        } else {
            write_line(format!(
                "Verified candidate {} retained at {}. {}",
                preparation.stage.version,
                preparation.stage.candidate.display(),
                preparation.reason
            ))?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    if args.stage {
        let staged =
            crate::self_update::staging::requested(&install_dir, &args.version, args.channel)
                .await?;
        if format.is_json() {
            print(&serde_json::to_value(&staged)?, format)?;
        } else {
            write_line(format!(
                "Verified candidate {} staged at {}; running binary unchanged. {}",
                staged.version,
                staged.candidate.display(),
                staged.reason
            ))?;
        }
        return Ok(ExitCode::SUCCESS);
    }

    if args.dry_run {
        let release = lookup(&args.version, channel).await?;
        let outcome = UpdateOutcome {
            channel,
            version: args.version,
            release: Some(release),
            previous_version: None,
            installed_version: None,
            install_dir,
            binary,
            dry_run: true,
            installed: false,
        };
        render_outcome(outcome, format)?;
        return Ok(ExitCode::SUCCESS);
    }

    let release =
        crate::self_update::install_requested_release(&args.version, &install_dir, args.channel)
            .await?;

    let outcome = UpdateOutcome {
        channel: release.channel,
        version: args.version,
        release: None,
        previous_version: release.previous,
        installed_version: Some(release.version),
        install_dir,
        binary,
        dry_run: false,
        installed: true,
    };
    render_outcome(outcome, format)?;
    Ok(ExitCode::SUCCESS)
}

fn resolve_install_dir(explicit: Option<&PathBuf>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.clone());
    }
    if let Some(path) = std::env::var_os("LABBY_INSTALL_DIR").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
    Ok(PathBuf::from(home).join(".local").join("bin"))
}

fn render_outcome(outcome: UpdateOutcome, format: OutputFormat) -> Result<()> {
    if format.is_json() {
        print(&serde_json::to_value(outcome)?, format)?;
        return Ok(());
    }
    write_line(outcome_text(&outcome))?;
    Ok(())
}

fn outcome_text(outcome: &UpdateOutcome) -> String {
    if let Some(release) = &outcome.release {
        return format!(
            "dry-run: would install labby {release} as {}; its download is verified during the installation",
            outcome.binary.display()
        );
    }
    let binary = outcome.binary.display();
    let installed = outcome
        .installed_version
        .as_deref()
        .unwrap_or(&outcome.version);
    match outcome.previous_version.as_deref() {
        Some(previous) if previous == installed => {
            format!("reinstalled labby {installed}: {binary}")
        }
        Some(previous) => format!("updated labby from {previous} to {installed}: {binary}"),
        None => format!("installed labby {installed}: {binary}"),
    }
}

#[cfg(test)]
#[path = "update"]
mod tests {
    mod regressions;

    use super::*;

    #[test]
    fn channel_arguments_default_stable_and_require_known_streams() {
        use clap::Parser;
        #[derive(Parser)]
        struct Fixture {
            #[command(flatten)]
            options: UpdateArgs,
        }
        assert_eq!(
            Fixture::try_parse_from(["labby"])
                .unwrap()
                .options
                .channel
                .unwrap_or_default(),
            crate::self_update::UpdateChannel::Stable
        );
        assert_eq!(
            Fixture::try_parse_from(["labby", "--channel", "dev"])
                .unwrap()
                .options
                .channel,
            Some(crate::self_update::UpdateChannel::Dev)
        );
        assert!(Fixture::try_parse_from(["labby", "--channel", "preview"]).is_err());
    }

    #[tokio::test]
    async fn dry_run_rejects_dev_tag_without_channel_opt_in() {
        use clap::Parser;
        #[derive(Parser)]
        struct Fixture {
            #[command(flatten)]
            options: UpdateArgs,
        }
        let mut args = Fixture::try_parse_from(["labby", "--version", "v1.2.3-dev.1", "--dry-run"])
            .unwrap()
            .options;
        // Not the default directory: this host's own installation can be on dev.
        let dir = tempfile::tempdir().unwrap();
        args.install_dir = Some(dir.path().to_path_buf());
        assert!(
            run(
                args,
                OutputFormat::from_json_flag(
                    true,
                    crate::output::ColorPolicy::Plain,
                    crate::output::RenderEnv::stdout()
                )
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn dry_run_rejects_noncanonical_release_tags() {
        use clap::Parser;
        #[derive(Parser)]
        struct Fixture {
            #[command(flatten)]
            options: UpdateArgs,
        }
        let format = OutputFormat::from_json_flag(
            true,
            crate::output::ColorPolicy::Plain,
            crate::output::RenderEnv::stdout(),
        );
        for tag in ["1.2.3", "v1.2.3\n", " v1.2.3", "v1.2.3 ", "v1.2.3-dev.1\n"] {
            let args = Fixture::try_parse_from(["labby", "--version", tag, "--dry-run"])
                .unwrap()
                .options;
            assert!(run(args, format).await.is_err(), "{tag:?}");
        }
    }
}

#[cfg(all(test, not(windows)))]
mod channel_tests;
