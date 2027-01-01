//! What is left of removed Codex accounts. An agent goes on until it stops when
//! its account is removed, and Codex can write its login in the account's home
//! again until then. So a removed account's home is deleted once more when the
//! last agent on it has stopped, and when Labby starts, in case it was stopped
//! before that. Claude accounts that Claude Code signs in have such a home too.
//!
//! The store remembers which accounts were removed, and only their homes go. A
//! store that cannot be read, or that lost its accounts, is no reason to delete
//! somebody's chats. A new store also remembers which homes it found.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use rusqlite::Connection;

use super::{Accounts, claude, codex, store};
use crate::{AccountId, Result};

/// The agents that run in each account's Codex home.
pub(super) type InUse = Arc<Mutex<HashMap<AccountId, Agents>>>;

pub(super) struct Agents {
    running: usize,
    /// Keeps a login that Labby holds fresh for them.
    keeper: tokio::task::AbortHandle,
}

impl Drop for Agents {
    fn drop(&mut self) {
        self.keeper.abort();
    }
}

/// An agent that runs, or is about to, in the Codex home of an account.
pub(crate) struct HomeUse {
    accounts: Accounts,
    account: AccountId,
}

impl HomeUse {
    /// The agent has stopped. The last one takes with it what is left of an
    /// account that was removed.
    pub(crate) async fn end(self) {
        let (accounts, account) = (self.accounts.clone(), self.account.clone());
        drop(self);
        if !accounts.homes_in_use(|homes| homes.contains_key(&account)) {
            accounts.clear_removed(&account).await;
        }
    }
}

impl Drop for HomeUse {
    fn drop(&mut self) {
        self.accounts.homes_in_use(|homes| {
            if let Some(agents) = homes.get_mut(&self.account) {
                agents.running -= 1;
                if agents.running == 0 {
                    homes.remove(&self.account);
                }
            }
        });
    }
}

impl Accounts {
    /// Say that an agent is about to run in the home of `account`.
    pub(crate) fn use_home(&self, account: &AccountId) -> HomeUse {
        self.homes_in_use(|homes| {
            let agents = homes.entry(account.clone()).or_insert_with(|| {
                let keeper = self.clone().keep_chatgpt_fresh(account.clone());
                Agents {
                    running: 0,
                    keeper: tokio::spawn(keeper).abort_handle(),
                }
            });
            agents.running += 1;
        });
        HomeUse {
            accounts: self.clone(),
            account: account.clone(),
        }
    }

    fn homes_in_use<T>(&self, work: impl FnOnce(&mut HashMap<AccountId, Agents>) -> T) -> T {
        work(&mut self.in_use.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Delete the Codex home of `account` if the account was removed. The store
    /// is held meanwhile, so that a borrowed account that is shared again gets
    /// its home after that.
    pub(super) async fn clear_removed(&self, account: &AccountId) {
        let (id, root) = (account.clone(), self.codex_root.clone());
        let cleared = self.blocking(move |connection| {
            Ok(store::was_removed(connection, &id)? && clear(&root, &id)?)
        });
        tell(account, cleared.await);
    }
}

/// Clear what a Labby that did not get to it left in `root`: the homes of
/// removed accounts and, in a folder that belongs to no account it knows of,
/// the login. The rest of such a folder stays, since a store that was replaced
/// can have lost the account whose chats those are.
pub(super) fn clear_at_start(connection: &Connection, root: &Path) {
    // Before the accounts, so that a folder is not younger than what is known.
    let homes = all_homes(root);
    let (kept, removed) = match store::known(connection) {
        Ok(known) => known,
        Err(error) => {
            tracing::warn!(
                surface = "agent_host",
                kind = error.kind(),
                %error,
                "the agent accounts could not be read, so no Codex folder was cleared"
            );
            return;
        }
    };
    for account in &removed {
        tell(account, clear(root, account));
    }
    let kept: HashSet<_> = kept.iter().filter_map(|id| parsed(id)).collect();
    for (id, home) in homes {
        if kept.contains(&id) {
            continue;
        }
        for login in [codex::LOGIN_FILE, claude::LOGIN_FILE] {
            match std::fs::remove_file(home.join(login)) {
                Ok(()) => tracing::info!(
                    surface = "agent_host",
                    account = %id,
                    "deleted the login in a folder of no agent account; the rest of the folder stays"
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => tracing::warn!(
                    surface = "agent_host",
                    account = %id,
                    %error,
                    "could not delete the login in a folder of no agent account"
                ),
            }
        }
    }
}

/// The homes that a new store finds in `root`. It is new because the one that
/// had their accounts was lost, perhaps until its owner puts it back.
pub(super) fn found(root: &Path) -> Vec<AccountId> {
    let homes = all_homes(root);
    if !homes.is_empty() {
        tracing::warn!(
            surface = "agent_host",
            homes = homes.len(),
            "Codex folders of agent accounts are here, but the file with the accounts was not; Labby made a new one and leaves these folders as they are"
        );
    }
    let ids = homes.into_iter().map(|(id, _)| id.to_string());
    ids.map(AccountId::new).collect()
}

/// The homes under `root` and those of Claude Code beside it.
fn all_homes(root: &Path) -> Vec<(uuid::Uuid, PathBuf)> {
    let mut homes = homes_in(root);
    homes.extend(homes_in(&claude::root(root)));
    homes
}

/// The folders in `root` that are named like homes of accounts.
fn homes_in(root: &Path) -> Vec<(uuid::Uuid, PathBuf)> {
    // No folder yet means no homes either.
    let entries = std::fs::read_dir(root).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| Some((parsed(entry.file_name().to_str()?)?, entry.path())))
        .collect()
}

/// Delete the home of `account`, of whichever agent. `false` when there was none.
fn clear(root: &Path, account: &AccountId) -> Result<bool> {
    let mut left = false;
    for home in [codex::home(root, account)?, claude::home(root, account)?] {
        if is_there(&home) {
            crate::remove_tree_now(&home)?;
            left = true;
        }
    }
    Ok(left)
}

fn parsed(id: &str) -> Option<uuid::Uuid> {
    uuid::Uuid::parse_str(id).ok()
}

/// Also when it is a link, which leads out of Labby's folder.
fn is_there(home: &Path) -> bool {
    home.symlink_metadata().is_ok()
}

fn tell(account: &AccountId, cleared: Result<bool>) {
    match cleared {
        Ok(false) => {}
        Ok(true) => tracing::info!(
            surface = "agent_host",
            %account,
            "deleted what an agent left of a removed Codex account"
        ),
        Err(error) => tracing::warn!(
            surface = "agent_host",
            %account,
            kind = error.kind(),
            %error,
            "could not delete what is left of a removed Codex account; Labby tries again when it starts"
        ),
    }
}

#[cfg(test)]
mod tests;
