//! Codex accounts: one `CODEX_HOME` per account. Codex keeps and refreshes
//! `auth.json` there itself; Labby only makes the folder and asks
//! `codex login status` whether it is signed in.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;

use crate::{AccountId, AgentHostError, Result};

const STATUS_TIMEOUT: Duration = Duration::from_secs(20);

/// Keeps Codex's login in `auth.json` in this home, not the OS keyring, so a
/// second account can never read the first one's login.
const CONFIG_TOML: &str = "# Written by Labby's agent host for one Codex account.\n\
cli_auth_credentials_store = \"file\"\n";

/// How the owner signs a Codex account in. Run on the Labby host; Codex
/// prints a URL and a one-time code and finishes when the owner approves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodexLogin {
    /// Program to run.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// The account's `CODEX_HOME`, set in the program's environment.
    pub codex_home: PathBuf,
    /// The same as one shell line.
    pub command: String,
}

impl CodexLogin {
    pub(super) fn new(program: &Path, codex_home: PathBuf) -> Self {
        let program = program.to_string_lossy().into_owned();
        let args = vec!["login".to_owned(), "--device-auth".to_owned()];
        let command = format!(
            "{}={} {} {}",
            super::CODEX_HOME_ENV,
            shell_quote(&codex_home.to_string_lossy()),
            shell_quote(&program),
            args.join(" ")
        );
        Self {
            program,
            args,
            codex_home,
            command,
        }
    }
}

/// The home for `id` under `root`. Ids are UUIDs, so the join cannot leave
/// `root`.
pub(super) fn home(root: &Path, id: &AccountId) -> Result<PathBuf> {
    uuid::Uuid::parse_str(id.as_str())
        .map_err(|_| AgentHostError::InvalidRequest(format!("account id `{id}` is malformed")))?;
    Ok(root.join(id.as_str()))
}

pub(super) fn prepare_home(home: &Path) -> Result<()> {
    if let Some(root) = home.parent() {
        private_dir(root, true)?;
    }
    private_dir(home, false)?;
    std::fs::write(home.join("config.toml"), CONFIG_TOML)?;
    Ok(())
}

/// `(ready, message)` for the account whose home is `home`.
pub(super) async fn status(program: &Path, home: &Path) -> (bool, String) {
    let login = || CodexLogin::new(program, home.to_path_buf()).command;
    if !home.join("auth.json").is_file() {
        return (false, format!("not signed in; run `{}`", login()));
    }
    let child = tokio::process::Command::new(program)
        .args(["login", "status"])
        .env(super::CODEX_HOME_ENV, home)
        // Codex reads `.codex/config.toml` in its working folder as project
        // config, so it runs in its own home, not wherever Labby runs.
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    match tokio::time::timeout(STATUS_TIMEOUT, child).await {
        Ok(Ok(status)) if status.success() => (true, "signed in".into()),
        Ok(Ok(_)) => (
            false,
            format!("Codex reports this login is not valid; run `{}`", login()),
        ),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => (
            false,
            format!(
                "`{}` is not installed or not on PATH",
                program.to_string_lossy()
            ),
        ),
        Ok(Err(_)) => (false, "could not run `codex login status`".into()),
        Err(_) => (false, "`codex login status` did not answer in time".into()),
    }
}

fn private_dir(path: &Path, may_exist: bool) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(may_exist);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(error) if may_exist && error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':'))
    {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}
