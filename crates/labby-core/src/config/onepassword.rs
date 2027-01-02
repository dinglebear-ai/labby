//! 1Password secret references (`op://vault/item/field`).
//!
//! A value that is an `op://` reference is read with `op read`, the 1Password
//! CLI, so the CLI's own sign-in applies: a service account token in
//! `OP_SERVICE_ACCOUNT_TOKEN`, a Connect server, or the desktop app. Labby
//! passes only the reference on the command line, never a token, and keeps
//! the value out of errors and logs. `LABBY_OP_PROGRAM` names another `op`
//! binary.

use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Environment variable that names the `op` binary to run.
pub const OP_PROGRAM_ENV: &str = "LABBY_OP_PROGRAM";

const SCHEME: &str = "op://";
const MAX_REFERENCE_BYTES: usize = 512;
const MAX_VALUE_BYTES: usize = 64 * 1024;
const MAX_DETAIL_CHARS: usize = 200;
const TIMEOUT: Duration = Duration::from_secs(30);

/// Why a reference could not be read. Never carries the secret value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OnePasswordError {
    /// The text is not a single-line `op://vault/item/field` reference.
    #[error("not a 1Password secret reference; expected op://vault/item/field")]
    InvalidReference,
    /// `op` could not be started.
    #[error("could not run the 1Password CLI `{program}`: {detail}")]
    Unavailable { program: String, detail: String },
    /// `op read` exited with an error.
    #[error("1Password could not read the reference: {detail}")]
    Failed { detail: String },
    /// `op read` did not finish in time.
    #[error("1Password did not answer within {} seconds", TIMEOUT.as_secs())]
    TimedOut,
    /// The value was empty, too large or not UTF-8.
    #[error("the 1Password value is empty, larger than 64 KiB or not UTF-8")]
    InvalidValue,
}

/// Whether `value` is meant as a 1Password reference.
#[must_use]
pub fn is_reference(value: &str) -> bool {
    value.starts_with(SCHEME)
}

/// Read `reference` with the `op` binary from `LABBY_OP_PROGRAM` or `PATH`.
pub fn read(reference: &str) -> Result<String, OnePasswordError> {
    let program = std::env::var_os(OP_PROGRAM_ENV)
        .filter(|program| !program.is_empty())
        .unwrap_or_else(|| OsString::from("op"));
    read_with(Path::new(&program), reference)
}

/// Read `reference` with `program`. Blocks for up to 30 seconds.
pub fn read_with(program: &Path, reference: &str) -> Result<String, OnePasswordError> {
    read_within(program, reference, TIMEOUT)
}

fn read_within(
    program: &Path,
    reference: &str,
    timeout: Duration,
) -> Result<String, OnePasswordError> {
    validate(reference)?;
    let unavailable = |error: std::io::Error| OnePasswordError::Unavailable {
        program: program.display().to_string(),
        detail: error.to_string(),
    };
    let mut child = Command::new(program)
        .args(["read", "--no-newline", "--"])
        .arg(reference)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(unavailable)?;
    let stdout = drain(child.stdout.take(), MAX_VALUE_BYTES + 1);
    let stderr = drain(child.stderr.take(), 4096);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(unavailable)? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                child.kill().ok();
                child.wait().ok();
                return Err(OnePasswordError::TimedOut);
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    // A helper `op` started can hold the pipes open after `op` exits, so the
    // deadline also bounds collecting them.
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let stdout = stdout
        .recv_timeout(remaining())
        .map_err(|_| OnePasswordError::TimedOut)?;
    let stderr = stderr
        .recv_timeout(remaining())
        .map_err(|_| OnePasswordError::TimedOut)?;
    if !status.success() {
        return Err(OnePasswordError::Failed {
            detail: detail(&stderr, status),
        });
    }
    let value = String::from_utf8(stdout).map_err(|_| OnePasswordError::InvalidValue)?;
    if value.is_empty() || value.len() > MAX_VALUE_BYTES {
        return Err(OnePasswordError::InvalidValue);
    }
    Ok(value)
}

fn validate(reference: &str) -> Result<(), OnePasswordError> {
    let path = reference
        .strip_prefix(SCHEME)
        .ok_or(OnePasswordError::InvalidReference)?;
    let segments = path.split('?').next().unwrap_or_default().split('/');
    if reference.len() > MAX_REFERENCE_BYTES
        || reference.chars().any(char::is_control)
        || segments.clone().count() < 3
        || segments.clone().any(str::is_empty)
    {
        return Err(OnePasswordError::InvalidReference);
    }
    Ok(())
}

/// Read up to `limit` bytes of `pipe` on its own thread. The thread outlives
/// a timed-out read until whatever holds the pipe closes it.
fn drain(pipe: Option<impl Read + Send + 'static>, limit: usize) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let limit = u64::try_from(limit).unwrap_or(u64::MAX);
            pipe.take(limit).read_to_end(&mut bytes).ok();
        }
        sender.send(bytes).ok();
    });
    receiver
}

/// The first line of `op`'s own error, which names the vault, item or field
/// it could not find but never a secret value.
fn detail(stderr: &[u8], status: std::process::ExitStatus) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text.lines().map(str::trim).find(|line| !line.is_empty());
    match line {
        Some(line) => line.chars().take(MAX_DETAIL_CHARS).collect(),
        None => format!("op exited with {status}"),
    }
}

#[cfg(all(test, unix))]
mod tests;
