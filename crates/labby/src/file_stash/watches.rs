//! Who is waiting for a file to land in a stash folder.
//!
//! A watch lives in memory only: it serves a handoff that is about to happen,
//! so it ends after its time, and a restart forgets it. The agent asks again.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Most watches one owner's stash holds at a time.
pub(crate) const MAX_WATCHES_PER_OWNER: usize = 16;
/// Most watches this Labby holds at a time.
pub(crate) const MAX_WATCHES: usize = 256;

/// Asks whether the agent behind a watch may still watch that stash. It is asked
/// for every file that lands, since someone can leave a Team while a watch runs.
pub(crate) type StillAllowed =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

struct Watch {
    owner: String,
    folder: String,
    inbox: String,
    still_allowed: StillAllowed,
    /// Unix seconds; the watch tells nobody from then on.
    expires_at: u64,
}

/// Why a new watch was not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WatchRefused {
    OwnerFull,
    Full,
}

/// One inbox to tell about a file that landed.
pub(crate) struct Watcher {
    pub(crate) inbox: String,
    /// Ask before telling it anything.
    pub(crate) still_allowed: StillAllowed,
    /// The folder the watch was made for, which holds the file's folder.
    pub(crate) folder: String,
    pub(crate) remaining_seconds: u64,
}

#[derive(Default)]
pub(crate) struct StashWatches {
    live: Mutex<Vec<Watch>>,
    /// Tests wait for these, so that they can say no notice is on its way.
    #[cfg(test)]
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

/// Whether a watch on `watched` covers a file in `folder`: the same folder or
/// one inside it. The empty folder holds only files with no folder.
pub(crate) fn covers(watched: &str, folder: &str) -> bool {
    folder == watched
        || (!watched.is_empty()
            && folder
                .strip_prefix(watched)
                .is_some_and(|rest| rest.starts_with('/')))
}

impl StashWatches {
    /// The watches that still run at `now`. Every caller goes through here, so
    /// expired watches never pile up.
    fn live(&self, now: u64) -> MutexGuard<'_, Vec<Watch>> {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        live.retain(|watch| watch.expires_at > now);
        live
    }

    /// Watch `folder` of `owner`'s stash for `inbox` until `expires_at`. The
    /// same inbox watching the same folder again only gets a new end time, and
    /// answers for itself anew.
    pub(crate) fn watch(
        &self,
        owner: &str,
        folder: &str,
        inbox: &str,
        still_allowed: StillAllowed,
        now: u64,
        expires_at: u64,
    ) -> Result<(), WatchRefused> {
        let mut live = self.live(now);
        if let Some(watch) = live
            .iter_mut()
            .find(|watch| watch.owner == owner && watch.folder == folder && watch.inbox == inbox)
        {
            watch.expires_at = expires_at;
            watch.still_allowed = still_allowed;
            return Ok(());
        }
        if live.iter().filter(|watch| watch.owner == owner).count() >= MAX_WATCHES_PER_OWNER {
            return Err(WatchRefused::OwnerFull);
        }
        if live.len() >= MAX_WATCHES {
            return Err(WatchRefused::Full);
        }
        live.push(Watch {
            owner: owner.to_owned(),
            folder: folder.to_owned(),
            inbox: inbox.to_owned(),
            still_allowed,
            expires_at,
        });
        Ok(())
    }

    /// Whether anyone watches any folder of `owner`'s stash. Saves ask this
    /// first, so that a stash nobody watches costs them nothing more.
    pub(crate) fn any(&self, owner: &str, now: u64) -> bool {
        self.live(now).iter().any(|watch| watch.owner == owner)
    }

    /// Whom to tell about a file that landed in `folder` of `owner`'s stash.
    /// Only watches of that same stash are ever returned.
    pub(crate) fn watchers(&self, owner: &str, folder: &str, now: u64) -> Vec<Watcher> {
        self.live(now)
            .iter()
            .filter(|watch| watch.owner == owner && covers(&watch.folder, folder))
            .map(|watch| Watcher {
                inbox: watch.inbox.clone(),
                still_allowed: Arc::clone(&watch.still_allowed),
                folder: watch.folder.clone(),
                remaining_seconds: watch.expires_at - now,
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn track(&self, task: tokio::task::JoinHandle<()>) {
        self.tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(task);
    }

    /// Wait until every notice that a save set off has been sent or given up.
    #[cfg(test)]
    pub(crate) async fn settled(&self) {
        loop {
            let tasks =
                std::mem::take(&mut *self.tasks.lock().unwrap_or_else(PoisonError::into_inner));
            if tasks.is_empty() {
                return;
            }
            for task in tasks {
                task.await.unwrap();
            }
        }
    }
}

#[cfg(test)]
mod tests;
