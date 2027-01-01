//! Claude accounts whose login Claude Code keeps itself: one
//! `CLAUDE_CONFIG_DIR` per account, where the owner signed in with
//! `claude auth login`. Labby never reads, copies or lends that login.
//!
//! Only the login is the account's own. Chats, settings, skills and plugins are
//! links to those of the user Labby runs as, which the accounts with a stored
//! token use too, so a chat can go on under another account.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::machine::CLAUDE_CONFIG_ENV;
use super::{Accounts, codex, login, store};
use crate::{AccountId, AccountLaunch, AgentHostError, Result, SecretValue};

/// Where Claude Code keeps its login, except on macOS with its Keychain.
pub(super) const LOGIN_FILE: &str = ".credentials.json";
/// Labby's own note that a sign-in finished here, and which one.
const SIGNED_IN: &str = ".labby-signed-in";
/// What all accounts share. Made when the user has none yet, so that Claude
/// Code does not make one in the account's folder.
const SHARED_FOLDERS: &[&str] = &["projects", "sessions", "file-history", "plugins"];
/// What they share if the user has it.
const SHARED_IF_THERE: &[&str] = &[
    "settings.json",
    "CLAUDE.md",
    "rules",
    "skills",
    "agents",
    "commands",
    "hooks",
    "output-styles",
    "plans",
    "tasks",
];

/// The folder with the homes of these accounts, beside the one with Codex's.
/// Labby's state export leaves it out, by this name. It is not called `claude`:
/// operators keep the folder that the adapter shares between chats there.
pub(super) fn root(codex_root: &Path) -> PathBuf {
    codex_root.with_file_name("claude-logins")
}

/// Whether the user Labby runs as may write in `folder`, which is made if it is
/// not there. Labby's own Linux service keeps `~/.claude` from itself.
fn is_open(folder: &Path) -> bool {
    if codex::private_dir(folder, true).is_err() {
        return false;
    }
    #[cfg(unix)]
    {
        use rustix::fs::Access;
        let all = Access::READ_OK | Access::WRITE_OK | Access::EXEC_OK;
        rustix::fs::access(folder, all).is_ok()
    }
    #[cfg(not(unix))]
    true
}

/// The home of the account `id`.
pub(super) fn home(codex_root: &Path, id: &AccountId) -> Result<PathBuf> {
    codex::home(&root(codex_root), id)
}

/// Make the account's folder, if it is not there, with links to what it shares
/// with `user`, the folder of the user Labby runs as.
pub(super) fn prepare(home: &Path, user: &Path) -> Result<()> {
    if let Some(root) = home.parent() {
        codex::private_dir(root, true)?;
    }
    codex::private_dir(home, true)?;
    for name in SHARED_FOLDERS {
        codex::private_dir(&user.join(name), true)?;
    }
    for name in SHARED_FOLDERS.iter().chain(SHARED_IF_THERE) {
        link(&user.join(name), &home.join(name))?;
    }
    Ok(())
}

/// Something of the account's own at `at` stays.
fn link(to: &Path, at: &Path) -> Result<()> {
    match std::fs::read_link(at) {
        Ok(now) if now == to => return Ok(()),
        // The user's folder has moved.
        Ok(_) => std::fs::remove_file(at)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Ok(()),
    }
    if !to.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    match std::os::unix::fs::symlink(to, at) {
        // Another chat that starts now made it.
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => Err(error)?,
        _ => {}
    }
    Ok(())
}

/// Note that a sign-in in `home` has finished.
pub(super) fn signed_in(home: &Path) -> Result<()> {
    Ok(std::fs::write(
        home.join(SIGNED_IN),
        uuid::Uuid::new_v4().to_string(),
    )?)
}

/// Which sign-in `home` holds. A login that Claude Code renews is the same one.
pub(super) fn which(home: &Path) -> Option<String> {
    std::fs::read_to_string(home.join(SIGNED_IN)).ok()
}

impl Accounts {
    /// Claude Code's folder under the accounts with a stored token. Labby's own
    /// `CLAUDE_CONFIG_DIR` is not it: the adapters do not get that one.
    pub(super) fn shared_claude_folder(&self) -> Result<PathBuf> {
        if let Some(folder) = &self.claude_folder {
            return Ok(folder.clone());
        }
        let usual = self.machine.home()?.join(".claude");
        if is_open(&usual) {
            return Ok(usual);
        }
        // No other account can keep chats there either, so these share their own.
        Ok(root(&self.codex_root).join("shared"))
    }

    /// How to start Claude Code under `record`, an account of this kind.
    pub(super) async fn claude_code_launch(
        &self,
        record: &store::StoredAccount,
    ) -> Result<AccountLaunch> {
        let home = home(&self.codex_root, &record.account.id)?;
        if which(&home).is_none() {
            return Err(AgentHostError::Conflict(format!(
                "the Claude account `{}` is not signed in; {}",
                record.account.label,
                login::sign_in_again(&record.account)
            )));
        }
        let (accounts, prepared) = (self.clone(), home.clone());
        tokio::task::spawn_blocking(move || prepare(&prepared, &accounts.shared_claude_folder()?))
            .await
            .map_err(super::join_error)??;
        Ok(AccountLaunch {
            account_id: record.account.id.clone(),
            env: config_env(&home),
        })
    }

    /// Whether Claude Code says that `record` is signed in.
    pub(super) async fn claude_code_status(
        &self,
        record: &store::StoredAccount,
    ) -> Result<(bool, String)> {
        let home = home(&self.codex_root, &record.account.id)?;
        let refused = format!("not signed in; {}", login::sign_in_again(&record.account));
        if which(&home).is_none() {
            return Ok((false, refused));
        }
        let command = self.claude_code(&home, "status");
        Ok(codex::signed_in(command, &self.claude_program, &refused).await)
    }

    /// Have Claude Code forget its login of `account`, where that is not in the
    /// folder that is about to go. Best effort.
    pub(super) async fn claude_code_sign_out(&self, account: &AccountId, home: &Path) {
        if !cfg!(target_os = "macos") || which(home).is_none() {
            return;
        }
        let command = self.claude_code(home, "logout");
        let (done, why) = codex::signed_in(command, &self.claude_program, "it refused").await;
        if !done {
            tracing::warn!(
                surface = "agent_host",
                %account,
                why,
                "Claude Code did not sign out of a removed account; its login can still be in the Keychain"
            );
        }
    }

    fn claude_code(&self, home: &Path, what: &str) -> tokio::process::Command {
        let mut command = codex::program(&self.claude_program, home);
        command.env(CLAUDE_CONFIG_ENV, home).args(["auth", what]);
        command
    }
}

fn config_env(home: &Path) -> BTreeMap<String, SecretValue> {
    let folder = SecretValue::new(home.to_string_lossy().into_owned());
    BTreeMap::from([(CLAUDE_CONFIG_ENV.to_owned(), folder)])
}

/// The folder of a sign-in for an account of this kind. It is the account's own
/// from the start, as macOS files the login under the folder's name.
pub(super) struct SignInHome {
    pub(super) path: PathBuf,
    /// Whether it goes with the sign-in, for an account that had none before.
    pub(super) discard: bool,
    /// Held until the folder is gone or kept, so that the next sign-in for the
    /// account cannot start in a folder that this one is about to delete.
    pub(super) _turn: tokio::sync::OwnedMutexGuard<()>,
}

impl Drop for SignInHome {
    fn drop(&mut self) {
        if self.discard
            && let Err(error) = crate::remove_tree_now(&self.path)
        {
            tracing::warn!(%error, "the folder of an unfinished Claude sign-in was not removed");
        }
    }
}

#[cfg(all(test, unix))]
#[path = "claude_tests.rs"]
mod tests;
