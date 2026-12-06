//! Pick up operator skills saved under `$LABBY_HOME/skills` without a restart.
//!
//! The watcher observes the skills directory recursively. While the directory
//! does not exist it watches `$LABBY_HOME` instead, so creating `skills/` and
//! dropping a skill into it is seen too. Bursts of events are coalesced into one
//! rescan. A rescan that finds the same skills publishes nothing; one that finds
//! a change publishes a new first-party generation through the same lock as
//! Artifact activations and then calls `on_change`, which tells connected MCP
//! clients that the resource list moved.
//!
//! A rescan that breaks a Skill limit keeps the previous skills live and logs
//! the limit. Platforms without a native file watcher rescan on a short poll.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::registry::{LocalRescanOutcome, first_party_generation_manager};

/// Quiet period that ends a burst of file events.
const DEBOUNCE: Duration = Duration::from_millis(400);

/// Start watching the operator skills directory for the life of the process.
pub(crate) fn spawn(on_change: impl Fn() + Send + Sync + 'static) {
    let home = labby_runtime::lab_home();
    let root = home.join("skills");
    // Make sure the manager exists before the first event; this is the scan
    // every later rescan is compared against.
    first_party_generation_manager();
    imp::spawn(home, root, Box::new(on_change));
}

/// Rescan off the async runtime and report what changed.
async fn rescan(on_change: &(dyn Fn() + Send + Sync)) {
    let outcome =
        tokio::task::spawn_blocking(|| first_party_generation_manager().rescan_local_skills())
            .await;
    match outcome {
        Ok(LocalRescanOutcome::Published { skills, rejected }) => {
            tracing::info!(
                subsystem = "skills",
                action = "skills.watch",
                skills,
                rejected,
                "skills directory changed; published the new skill set"
            );
            on_change();
        }
        Ok(LocalRescanOutcome::Unchanged) => {
            tracing::debug!(
                subsystem = "skills",
                action = "skills.watch",
                "skills directory event left the skill set unchanged"
            );
        }
        Ok(LocalRescanOutcome::Rejected(reason)) => {
            tracing::warn!(
                subsystem = "skills",
                action = "skills.watch",
                reason = ?reason,
                "skills directory change was not applied; the previous skills stay live"
            );
        }
        Err(error) => {
            tracing::warn!(
                subsystem = "skills",
                action = "skills.watch",
                error = %error,
                "skills directory rescan failed"
            );
        }
    }
}

/// Whether `path` is the skills directory or inside it.
fn is_under(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

#[cfg(unix)]
mod imp {
    use super::{DEBOUNCE, PathBuf, is_under, rescan};
    use notify::{EventKind, RecursiveMode, Watcher as _};
    use tokio::sync::mpsc;

    /// Which directory the OS watcher is attached to.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Target {
        /// `$LABBY_HOME`, waiting for `skills/` to appear.
        Home,
        /// `$LABBY_HOME/skills`, recursively.
        Root,
    }

    pub(super) fn spawn(home: PathBuf, root: PathBuf, on_change: Box<dyn Fn() + Send + Sync>) {
        let (tx, mut rx) = mpsc::channel::<()>(1);
        let filter_root = root.clone();
        let watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
            let Ok(event) = result else { return };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            if event.paths.iter().any(|path| is_under(path, &filter_root)) {
                // A full channel already has a pending wake-up.
                let _ = tx.try_send(());
            }
        });
        let mut watcher = match watcher {
            Ok(watcher) => watcher,
            Err(error) => {
                tracing::warn!(
                    subsystem = "skills",
                    action = "skills.watch",
                    error = %error,
                    "skills directory watcher could not start; new skills load after a restart"
                );
                return;
            }
        };
        let mut target = None;
        attach(&mut watcher, &mut target, &home, &root);
        if target.is_none() {
            return;
        }
        tracing::info!(
            subsystem = "skills",
            action = "skills.watch",
            path = %root.display(),
            "watching the skills directory; added, edited, and removed skills load without a restart"
        );
        tokio::spawn(async move {
            while rx.recv().await.is_some() {
                // Wait for the burst to settle: an editor save or a copied
                // skill directory arrives as many events.
                while tokio::time::timeout(DEBOUNCE, rx.recv()).await == Ok(Some(())) {}
                attach(&mut watcher, &mut target, &home, &root);
                rescan(on_change.as_ref()).await;
            }
        });
    }

    /// Point the watcher at the skills directory when it exists, else at home.
    fn attach(
        watcher: &mut notify::RecommendedWatcher,
        target: &mut Option<Target>,
        home: &PathBuf,
        root: &PathBuf,
    ) {
        let wanted = if root.is_dir() {
            Target::Root
        } else {
            Target::Home
        };
        if *target == Some(wanted) {
            return;
        }
        let previous = match *target {
            Some(Target::Root) => Some(root),
            Some(Target::Home) => Some(home),
            None => None,
        };
        if let Some(previous) = previous
            && let Err(error) = watcher.unwatch(previous)
        {
            // The directory is usually already gone, which drops its watch.
            tracing::debug!(
                subsystem = "skills",
                action = "skills.watch",
                error = %error,
                "skills directory watcher could not detach"
            );
        }
        let attached = match wanted {
            Target::Root => watcher.watch(root, RecursiveMode::Recursive),
            Target::Home => watcher.watch(home, RecursiveMode::NonRecursive),
        };
        match attached {
            Ok(()) => *target = Some(wanted),
            Err(error) => {
                tracing::warn!(
                    subsystem = "skills",
                    action = "skills.watch",
                    path = %root.display(),
                    error = %error,
                    "skills directory watcher could not attach; new skills load after a restart"
                );
                *target = None;
            }
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use super::{PathBuf, rescan};
    use std::time::Duration;

    /// Poll interval where no native watcher is built in.
    const POLL: Duration = Duration::from_secs(5);

    pub(super) fn spawn(_home: PathBuf, _root: PathBuf, on_change: Box<dyn Fn() + Send + Sync>) {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(POLL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;
            loop {
                interval.tick().await;
                rescan(on_change.as_ref()).await;
            }
        });
    }
}
