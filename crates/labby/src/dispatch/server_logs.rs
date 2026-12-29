//! Shared dispatch layer for the `server_logs` operator tool.
//!
//! This is intentionally narrow: it reads Labby's own rolling process logs.
//! It does not reintroduce syslog ingestion, fleet log storage, or external
//! host log collection.

mod catalog;
mod client;
mod dispatch;
mod params;

pub use catalog::ACTIONS;
pub(crate) use client::{keep_server_log_dir, log_dir_to_write};
pub use dispatch::dispatch;

/// A day's log at or above this size usually means something is flooding it.
/// The writer (`log_fmt::rolling_file`) bounds the directory as a whole.
pub const LOG_DAY_WARN_BYTES: u64 = 100 * 1024 * 1024;

/// One retained day of logs at or above [`LOG_DAY_WARN_BYTES`]. `name` is the
/// day's first file; `bytes` counts all of the day's files.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct OversizedLogFile {
    pub name: String,
    pub bytes: u64,
}

/// Retained days at or above [`LOG_DAY_WARN_BYTES`], newest first.
///
/// # Errors
/// Returns an error when the log directory cannot be read, so a caller can
/// say the size is unknown instead of reporting a healthy empty list.
pub fn oversized_log_files() -> Result<Vec<OversizedLogFile>, crate::dispatch::error::ToolError> {
    oversized_log_files_in(&client::log_dir(), LOG_DAY_WARN_BYTES)
}

/// The directory the retained logs are read from.
pub(crate) fn log_dir() -> std::path::PathBuf {
    client::log_dir()
}

/// The log file written to last.
pub(crate) fn newest_log_file() -> Option<std::path::PathBuf> {
    client::log_files(&client::log_dir())
        .ok()?
        .pop()
        .map(|file| file.path)
}

pub(crate) fn oversized_log_files_in(
    dir: &std::path::Path,
    threshold: u64,
) -> Result<Vec<OversizedLogFile>, crate::dispatch::error::ToolError> {
    Ok(oversized_of(&client::log_files(dir)?, threshold))
}

/// The days at or above `threshold`, newest first (`log_files` lists oldest
/// first).
fn oversized_of(files: &[client::LogFile], threshold: u64) -> Vec<OversizedLogFile> {
    let mut days = Vec::<OversizedLogFile>::new();
    for file in files.iter().rev() {
        let name = crate::log_fmt::rolling_file::parse_log_name(&file.name).map_or_else(
            || file.name.clone(),
            |(day, _)| crate::log_fmt::rolling_file::log_name(day, 0),
        );
        match days.iter_mut().find(|day| day.name == name) {
            Some(day) => day.bytes = day.bytes.saturating_add(file.bytes),
            None => days.push(OversizedLogFile {
                name,
                bytes: file.bytes,
            }),
        }
    }
    days.retain(|day| day.bytes >= threshold);
    days
}

/// Tail the local `labby` systemd journal for the CLI adapter.
pub fn tail_service_journal(lines: usize, follow: bool) -> anyhow::Result<()> {
    use std::process::{Command, Stdio};
    let mut command = Command::new("journalctl");
    command.args(["-u", "labby"]);
    command.args(["-n", &lines.to_string(), "-o", "cat"]);
    if follow {
        command.arg("-f");
    }
    let status = command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;
    if status.success() || reader_closed_pipe(status) {
        Ok(())
    } else {
        anyhow::bail!("Labby journal command exited with {status}")
    }
}

/// Whether the command ended because its reader stopped early (`... | head`).
fn reader_closed_pipe(status: std::process::ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        status.signal() == Some(nix::sys::signal::Signal::SIGPIPE as i32)
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        false
    }
}

use labby_primitives::plugin::{Category, PluginMeta};

/// Compile-time metadata for the server log viewer.
pub const META: PluginMeta = PluginMeta {
    name: "server_logs",
    display_name: "Server Logs",
    description: "View and filter Labby's own rolling server process logs",
    category: Category::Bootstrap,
    docs_url: "https://github.com/dinglebear-ai/labby",
    required_env: &[],
    optional_env: &[],
    default_port: None,
    supports_multi_instance: false,
};
