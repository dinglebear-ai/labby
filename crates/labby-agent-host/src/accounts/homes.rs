//! What is left of removed Codex accounts. An agent goes on until it stops when
//! its account is removed, and Codex can write its login in the account's home
//! again until then. So a removed account's home is deleted once more when the
//! last agent on it has stopped, and when Labby starts, in case it was stopped
//! before that.
//!
//! The store remembers which accounts were removed, and only their homes go. A
//! store that cannot be read, or that lost its accounts, is no reason to delete
//! somebody's chats.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use rusqlite::Connection;

use super::{Accounts, codex, store};
use crate::{AccountId, Result};

/// How many agents run in each account's Codex home.
pub(super) type InUse = Arc<Mutex<HashMap<AccountId, usize>>>;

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
                *agents -= 1;
                if *agents == 0 {
                    homes.remove(&self.account);
                }
            }
        });
    }
}

impl Accounts {
    /// Say that an agent is about to run in the home of `account`.
    pub(crate) fn use_home(&self, account: &AccountId) -> HomeUse {
        self.homes_in_use(|homes| *homes.entry(account.clone()).or_default() += 1);
        HomeUse {
            accounts: self.clone(),
            account: account.clone(),
        }
    }

    fn homes_in_use<T>(&self, work: impl FnOnce(&mut HashMap<AccountId, usize>) -> T) -> T {
        work(&mut self.in_use.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Delete the Codex home of `account` if the account was removed.
    pub(super) async fn clear_removed(&self, account: &AccountId) {
        let id = account.clone();
        let cleared = async {
            if !self
                .blocking(move |connection| store::was_removed(connection, &id))
                .await?
            {
                return Ok(false);
            }
            let home = codex::home(&self.codex_root, account)?;
            let left = is_there(&home);
            crate::remove_tree(&home).await?;
            Ok(left)
        };
        tell(account, cleared.await);
    }
}

/// Clear what a Labby that did not get to it left in `root`: the homes of
/// removed accounts and, in a folder that belongs to no account it knows of,
/// the login. The rest of such a folder stays, since a store that was replaced
/// can have lost the account whose chats those are.
pub(super) fn clear_at_start(connection: &mut Connection, root: &Path) {
    let (accounts, removed) = match store::known(connection) {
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
        let cleared = codex::home(root, account).and_then(|home| {
            let left = is_there(&home);
            if left {
                crate::remove_tree_now(&home)?;
            }
            Ok(left)
        });
        tell(account, cleared);
    }
    let accounts: HashSet<_> = accounts.iter().filter_map(|id| parsed(id)).collect();
    // No folder yet means no homes either.
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().filter(|name| {
            parsed(name).is_some_and(|id| !accounts.contains(&id))
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
        }) else {
            continue;
        };
        match std::fs::remove_file(entry.path().join(codex::LOGIN_FILE)) {
            Ok(()) => tracing::info!(
                surface = "agent_host",
                account = id,
                "deleted the Codex login in a folder of no agent account; the rest of the folder stays"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                surface = "agent_host",
                account = id,
                %error,
                "could not delete the Codex login in a folder of no agent account"
            ),
        }
    }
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
