//! Codex accounts: one `CODEX_HOME` per account. Codex keeps and refreshes
//! `auth.json` there itself; Labby only makes the folder and asks
//! `codex login status` whether it is signed in.

use std::io::{BufRead as _, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;

use crate::{AccountId, AgentHostError, Result};

const STATUS_TIMEOUT: Duration = Duration::from_secs(20);

/// Keeps Codex's login in `auth.json` in this home, not the OS keyring, so a
/// second account can never read the first one's login.
pub(super) const CONFIG_TOML: &str = "# Written by Labby's agent host for one Codex account.\n\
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

/// Where Codex keeps its login in a `CODEX_HOME`.
pub(crate) const LOGIN_FILE: &str = "auth.json";
/// Homes of sign-ins that are not finished, beside the accounts' own.
const SIGN_IN_PREFIX: &str = ".sign-in-";
/// Far longer than a sign-in lasts, so a home this old belongs to none.
const LEFT_BEHIND: Duration = Duration::from_hours(1);

/// The home for `id` under `root`. Ids are UUIDs, so the join cannot leave
/// `root`.
pub(super) fn home(root: &Path, id: &AccountId) -> Result<PathBuf> {
    uuid::Uuid::parse_str(id.as_str())
        .map_err(|_| AgentHostError::InvalidRequest(format!("account id `{id}` is malformed")))?;
    Ok(root.join(id.as_str()))
}

/// Copy the file Codex keeps `session` in from one home to another, where Codex
/// then finds it by its name. A fork's file goes on from its original's, so that
/// one comes along. The first ones stay: the session can still go on there when
/// the rest of the move fails, and forks there can need them.
pub(super) fn copy_session(from: &Path, to: &Path, session: &str) -> Result<()> {
    let mut wanted = Some(session.to_owned());
    let mut files = Vec::new();
    while let Some(id) = wanted {
        let file = rollouts(from, &id)?
            .pop()
            .filter(|file| files.iter().all(|(_, known)| known != file))
            .ok_or_else(|| AgentHostError::NotFound("the chat's Codex session".into()))?;
        wanted = original(&file)?;
        files.push((id, file));
    }
    for (index, (id, file)) in files.iter().enumerate().rev() {
        let old = rollouts(to, id)?.pop();
        // Codex only adds to a file, so the longer one of an original has all.
        if index > 0
            && let Some(old) = &old
            && (is_compressed(old) || old.metadata()?.len() >= file.metadata()?.len())
        {
            continue;
        }
        let target = to.join(file.strip_prefix(from).unwrap_or(file));
        if let Some(folder) = target.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let part = target.with_extension("part");
        std::fs::copy(file, &part)?;
        if let Some(old) = old {
            std::fs::remove_file(old)?;
        }
        std::fs::rename(part, target)?;
    }
    Ok(())
}

/// The file of a session: `sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl`, with
/// `.zst` when Codex compressed it. Codex has it once.
pub(crate) fn rollouts(home: &Path, session: &str) -> Result<Vec<PathBuf>> {
    let id = uuid::Uuid::parse_str(session)
        .map_err(|_| AgentHostError::InvalidRequest("the Codex session id is malformed".into()))?;
    let names = ["jsonl", "jsonl.zst"].map(|kind| format!("-{id}.{kind}"));
    find(home, |file| {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        names.iter().any(|end| name.ends_with(end))
    })
}

/// What a delete would do to the file of a session in a home.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Kept {
    Missing,
    /// Nothing there needs it.
    Free,
    /// A fork there does: Codex opens none without its original.
    Needed,
    /// A later session there cannot be read, so it may be a fork that does.
    Unclear,
}

/// Whether a session in `home` is a fork of `session`. Those that are `going`
/// as well do not count, nor any that cannot be read.
pub(crate) fn has_fork(home: &Path, session: &str, going: &[String]) -> Result<bool> {
    let is_fork = |file: &Path| {
        is_session(file)
            && !is_before(file, session)
            && base(file).is_ok_and(|base| base.is_some_and(|(id, _)| id == session))
            && !id_in(file).is_some_and(|id| going.contains(&id.to_string()))
    };
    Ok(!find(home, is_fork)?.is_empty())
}

pub(super) fn copy_in(home: &Path, session: &str, going: &[String]) -> Result<Kept> {
    if rollouts(home, session)?.is_empty() {
        return Ok(Kept::Missing);
    }
    if has_fork(home, session, going)? {
        return Ok(Kept::Needed);
    }
    let unread = |file: &Path| is_session(file) && base(file).is_err() && !is_before(file, session);
    Ok(if find(home, unread)?.is_empty() {
        Kept::Free
    } else {
        Kept::Unclear
    })
}

fn is_session(file: &Path) -> bool {
    is_compressed(file) || file.extension().is_some_and(|kind| kind == "jsonl")
}

/// The id of the session in `file`, by its name.
pub(crate) fn id_in(file: &Path) -> Option<uuid::Uuid> {
    let name = file.file_name()?.to_string_lossy();
    let stem = name.trim_end_matches(".zst").trim_end_matches(".jsonl");
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    uuid::Uuid::parse_str(id).ok()
}

/// Whether `file` is `session`'s own, or of one that began before it and so is
/// no fork of it. Codex's ids (UUID version 7) go up with time.
fn is_before(file: &Path, session: &str) -> bool {
    let (Some(id), Ok(session)) = (id_in(file), uuid::Uuid::parse_str(session)) else {
        return false;
    };
    let timed = id.get_version_num() == 7 && session.get_version_num() == 7;
    id == session || (timed && id < session)
}

/// The session files in `home` that `wanted` takes.
fn find(home: &Path, wanted: impl Fn(&Path) -> bool) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut folders = vec![home.join("archived_sessions"), home.join("sessions")];
    while let Some(folder) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                folders.push(entry.path());
            } else if wanted(&entry.path()) {
                found.push(entry.path());
            }
        }
    }
    Ok(found)
}

pub(crate) fn is_compressed(file: &Path) -> bool {
    file.extension().is_some_and(|kind| kind == "zst")
}

/// The session whose file the one in `file` goes on from, if it is a fork.
fn original(file: &Path) -> Result<Option<String>> {
    is_plain(file)?;
    Ok(base(file)?.map(|(id, _)| id))
}

/// Refuse a file that cannot be copied as it is: Codex would not open half a
/// history.
pub(crate) fn is_plain(file: &Path) -> Result<()> {
    if is_compressed(file) {
        return Err(AgentHostError::InvalidRequest(
            "Codex has compressed a part of this chat".into(),
        ));
    }
    Ok(())
}

/// What a session file says, compressed or not.
pub(crate) fn read(file: &Path) -> std::io::Result<Box<dyn Read>> {
    let plain = std::fs::File::open(file)?;
    Ok(if is_compressed(file) {
        Box::new(zstd::Decoder::new(plain)?)
    } else {
        Box::new(plain)
    })
}

/// The session whose file the one in `file` goes on from, if it is a fork, and
/// how much of that it needs, in bytes, if it says so.
pub(crate) fn base(file: &Path) -> Result<Option<(String, Option<u64>)>> {
    let mut first = String::new();
    std::io::BufReader::new(read(file)?).read_line(&mut first)?;
    let meta: serde_json::Value = serde_json::from_str(&first)
        .map_err(|_| AgentHostError::InvalidRequest("the chat's Codex session is odd".into()))?;
    let base = &meta["payload"]["history_base"];
    let end = base["end_byte_offset"].as_u64();
    Ok(base["thread_id"].as_str().map(|id| (id.to_owned(), end)))
}

pub(super) fn prepare_home(home: &Path) -> Result<()> {
    if let Some(root) = home.parent() {
        private_dir(root, true)?;
    }
    private_dir(home, false)?;
    std::fs::write(home.join("config.toml"), CONFIG_TOML)?;
    Ok(())
}

/// A home for one sign-in, removed when dropped. Codex signs in there, not in
/// an account's own home, whose login must outlast a sign-in that fails.
pub(super) fn sign_in_home(root: &Path) -> Result<tempfile::TempDir> {
    let home = sign_in_folder(root)?;
    std::fs::write(home.path().join("config.toml"), CONFIG_TOML)?;
    Ok(home)
}

/// An empty folder for one sign-in's settings, for Labby alone. Never in the
/// shared temporary folder: a sandboxed agent can usually write there, and so
/// could name a program in the settings that the sign-in then runs outside the
/// sandbox.
pub(super) fn sign_in_folder(root: &Path) -> Result<tempfile::TempDir> {
    private_dir(root, true)?;
    let mut folder = tempfile::Builder::new();
    folder.prefix(SIGN_IN_PREFIX);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        folder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    Ok(folder.tempdir_in(root)?)
}

/// Move the login in the sign-in home `from` to an account's `home`.
pub(super) fn take_login(from: &Path, home: &Path) -> Result<()> {
    if !home.is_dir() {
        prepare_home(home)?;
    }
    std::fs::rename(from.join(LOGIN_FILE), home.join(LOGIN_FILE))?;
    Ok(())
}

/// Whether `home` holds a Codex login.
pub(super) fn has_login(home: &Path) -> bool {
    home.join(LOGIN_FILE).is_file()
}

/// Which ChatGPT account and workspace is signed in, as a hash that is the same
/// on every machine. `None` when nobody is, or the login does not say, as one
/// by API key.
pub(super) fn identity(home: &Path) -> Option<String> {
    use sha2::Digest as _;

    let login = std::fs::read(home.join(LOGIN_FILE)).ok()?;
    let login: serde_json::Value = serde_json::from_slice(&login).ok()?;
    let claims = claims(login["tokens"]["id_token"].as_str()?)?;
    let who = &claims["https://api.openai.com/auth"];
    let user = who["chatgpt_user_id"]
        .as_str()
        .or(who["user_id"].as_str())?;
    let workspace = who["chatgpt_account_id"].as_str().unwrap_or_default();
    let digest = sha2::Sha256::digest(format!("labby-codex-login/v1/{user}/{workspace}"));
    Some(super::hex(&digest[..16]))
}

/// What the identity token `token` says, without a check of who signed it.
pub(super) fn claims(token: &str) -> Option<serde_json::Value> {
    use base64::Engine as _;

    let claims = token.split('.').nth(1)?.trim_end_matches('=');
    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(claims);
    serde_json::from_slice(&claims.ok()?).ok()
}

/// Remove sign-in homes a Labby that was killed left behind.
pub(super) fn remove_left_behind(root: &Path) {
    let old = |entry: &std::fs::DirEntry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with(SIGN_IN_PREFIX)
            && entry
                .metadata()
                .and_then(|data| data.modified())
                .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > LEFT_BEHIND))
    };
    // No folder yet means no sign-ins either.
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        if old(&entry) {
            if let Err(error) = std::fs::remove_dir_all(entry.path()) {
                tracing::warn!(%error, "an old Codex sign-in folder was not removed");
            }
        }
    }
}

/// Codex for the account whose home is `home`.
pub(super) fn command(codex: &Path, home: &Path) -> tokio::process::Command {
    let mut command = program(codex, home);
    command.env(super::CODEX_HOME_ENV, home);
    command
}

/// An agent program that runs in `folder`, told nothing else of Labby's and
/// with nobody to talk to.
pub(super) fn program(program: &Path, folder: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command
        // Labby's environment can hold secrets, or a key that changes the answer.
        .env_clear()
        .envs(crate::provider::inherited_env(std::env::vars()))
        .envs(super::network_env())
        // Codex reads `.codex/config.toml` in its working folder as project
        // config, so it runs in its own home, not wherever Labby runs.
        .current_dir(folder)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

/// `(ready, message)` for the account whose home is `home`.
pub(super) async fn status(program: &Path, home: &Path) -> (bool, String) {
    let login = || CodexLogin::new(program, home.to_path_buf()).command;
    if !home.join(LOGIN_FILE).is_file() {
        return (
            false,
            format!(
                "not signed in; sign in again, or run `{}` on Labby's host",
                login()
            ),
        );
    }
    let mut command = command(program, home);
    command.args(["login", "status"]);
    let refused = format!(
        "Codex reports this login is not valid; sign in again, or run `{}` on Labby's host",
        login()
    );
    signed_in(command, program, &refused).await
}

/// `(ready, message)` from a `command` of `program` that succeeds when it is
/// signed in; `refused` is what to say when it is not.
pub(super) async fn signed_in(
    mut command: tokio::process::Command,
    program: &Path,
    refused: &str,
) -> (bool, String) {
    let child = command.stdout(Stdio::null()).status();
    let program = program.to_string_lossy();
    match tokio::time::timeout(STATUS_TIMEOUT, child).await {
        Ok(Ok(status)) if status.success() => (true, "signed in".into()),
        Ok(Ok(_)) => (false, refused.to_owned()),
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => (
            false,
            format!(
                "`{program}` is not installed, or not on the PATH of the user Labby runs as; install it there, then check again"
            ),
        ),
        Ok(Err(error)) => (
            false,
            format!(
                "could not run `{program}` on Labby's host: {}",
                error.kind()
            ),
        ),
        Err(_) => (
            false,
            format!("`{program}` did not answer in time; check again in a moment"),
        ),
    }
}

pub(super) fn private_dir(path: &Path, may_exist: bool) -> Result<()> {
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

pub(super) fn shell_quote(value: &str) -> String {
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
