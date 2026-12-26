//! `labby host update` — install the latest release on this host.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::Args;

use crate::output::{OutputFormat, print};

#[derive(Debug, Args, Clone)]
pub struct UpdateArgs {
    /// Release channel; stable by default. Automatic checks retain the saved selection.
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
    /// Look up the release and print what would be installed, without installing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, serde::Serialize)]
struct UpdateOutcome {
    channel: crate::self_update::UpdateChannel,
    version: String,
    /// The published release that a preview found for `version`.
    #[serde(skip_serializing_if = "Option::is_none")]
    release: Option<String>,
    install_dir: PathBuf,
    binary: PathBuf,
    dry_run: bool,
    installed: bool,
}

pub async fn run(args: UpdateArgs, format: OutputFormat) -> Result<ExitCode> {
    if cfg!(windows) {
        anyhow::bail!(
            "labby host update is not supported on Windows; close Labby and rerun the verified PowerShell installer described at https://github.com/dinglebear-ai/labby#quick-start to update labby.exe"
        );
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
    let channel = args.channel.unwrap_or_default();
    crate::self_update::validate_requested_release(&args.version, channel)?;
    let install_dir = resolve_install_dir(args.install_dir.as_ref())?;
    let binary = install_dir.join("labby");

    if args.dry_run {
        let release = crate::self_update::published_release(&args.version, channel).await?;
        let outcome = UpdateOutcome {
            channel,
            version: args.version,
            release: Some(release),
            install_dir,
            binary,
            dry_run: true,
            installed: false,
        };
        render_outcome(outcome, format)?;
        return Ok(ExitCode::SUCCESS);
    }

    crate::self_update::install_requested_release(&args.version, &install_dir, channel).await?;

    let outcome = UpdateOutcome {
        channel,
        version: args.version,
        release: None,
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
    if let Some(release) = &outcome.release {
        println!(
            "dry-run: would install labby {release} as {}; its download is verified during the installation",
            outcome.binary.display()
        );
    } else {
        println!("updated labby: {}", outcome.binary.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
        let args = Fixture::try_parse_from(["labby", "--version", "v1.2.3-dev.1", "--dry-run"])
            .unwrap()
            .options;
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
