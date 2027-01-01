use std::process::ExitCode;

use anyhow::Result;
use clap::Subcommand;

use crate::dispatch::gateway::code_mode;

#[derive(Debug, clap::Args)]
pub struct InternalArgs {
    #[command(subcommand)]
    pub command: InternalCommand,
}

#[derive(Debug, Subcommand)]
pub enum InternalCommand {
    /// Run the sandboxed Code Mode JavaScript helper process.
    #[command(hide = true)]
    CodeModeRunner,
    /// Put back the state that a failed update found, for the update ORDER.
    #[cfg(target_os = "linux")]
    #[command(hide = true)]
    PutBackState { order: String },
}

pub fn run(args: InternalArgs) -> Result<ExitCode> {
    match args.command {
        InternalCommand::CodeModeRunner => Ok(code_mode::run_code_mode_runner_stdio()),
        #[cfg(target_os = "linux")]
        InternalCommand::PutBackState { order } => {
            let paths = crate::installation::InstallationPaths::resolve()?;
            // Labby is stopped, and stays so meanwhile.
            let _lock = crate::installation::InstallationLifecycleLock::acquire_recovery(&paths)?;
            crate::in_place::state_copy::put_back(paths.root(), &order)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
