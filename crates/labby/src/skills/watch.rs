//! Pick up operator skills saved under `$LABBY_HOME/skills` without a restart.
//!
//! The watcher observes the skills directory recursively, plus `$LABBY_HOME`
//! itself, so creating, removing, or replacing `skills/` is seen too. Bursts of
//! events are coalesced into one rescan, and one rescan runs as the watcher
//! starts to cover changes made since the startup scan. A rescan that finds the same skills publishes nothing; one that finds
//! a change publishes a new first-party generation through the same lock as
//! Artifact activations and then calls `on_change`, which tells connected MCP
//! clients that the resource list moved.
//!
//! When the operator's own skills break a Skill limit, the rescan keeps the
//! previous skills live and logs the limit; a git skill source that breaks one
//! is left out. Platforms without a native file watcher rescan on a short poll.

use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use super::registry::{LocalRescanOutcome, first_party_generation_manager};

/// Quiet period that ends a burst of file events.
const DEBOUNCE: Duration = Duration::from_millis(400);

/// Start watching the operator skills directory for the life of the process.
pub(crate) async fn run_owned(
    on_change: impl Fn() + Send + Sync + 'static,
    drain: Option<Arc<dyn RuntimeDrainSource>>,
    cancel: CancellationToken,
) {
    let home = labby_runtime::lab_home();
    let root = home.join("skills");
    // Make sure the manager exists before the first event; this is the scan
    // every later rescan is compared against.
    first_party_generation_manager();
    let on_change: Arc<dyn Fn() + Send + Sync> = Arc::new(on_change);
    imp::run_owned(
        home,
        root,
        Box::new(move |lease| {
            let on_change = Arc::clone(&on_change);
            Box::pin(async move {
                let _reported = rescan(on_change.as_ref(), lease).await;
            })
        }),
        drain,
        cancel,
    )
    .await;
}

/// Work run once at start and after each settled burst of events.
type OnBurst = Box<
    dyn Fn(Option<Arc<dyn RuntimeDrainLease>>) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// Paths an event under the skills directory can arrive with: the configured
/// path and, where `$LABBY_HOME` sits behind a symlink, its resolved form
/// (macOS FSEvents reports resolved paths, e.g. `/private/var/...`).
fn event_roots(home: &Path, root: &Path) -> Vec<PathBuf> {
    let mut roots = vec![root.to_path_buf()];
    if let Ok(resolved) = std::fs::canonicalize(home).map(|home| home.join("skills"))
        && resolved != root
    {
        roots.push(resolved);
    }
    roots
}

/// Rescan off the async runtime, publish, and report what changed.
async fn rescan(
    on_change: &(dyn Fn() + Send + Sync),
    lease: Option<Arc<dyn RuntimeDrainLease>>,
) -> Result<(), String> {
    // The scan may continue even if the outer async task is canceled. Hold
    // a clone inside the blocking closure, and keep the outer lease through
    // publication reporting and the callback.
    let worker_lease = lease.clone();
    let result = publish(on_change, move || {
        let _lease = worker_lease;
        first_party_generation_manager().rescan_local_skills()
    })
    .await;
    drop(lease);
    result
}

/// Run `scan` off the async runtime and report what changed. Returns the
/// reason when the new skill set was refused and the previous one stays live.
pub(super) async fn publish(
    on_change: &(dyn Fn() + Send + Sync),
    scan: impl FnOnce() -> LocalRescanOutcome + Send + 'static,
) -> Result<(), String> {
    let outcome = tokio::task::spawn_blocking(scan).await;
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
            Ok(())
        }
        Ok(LocalRescanOutcome::Unchanged) => {
            tracing::debug!(
                subsystem = "skills",
                action = "skills.watch",
                "skills directory event left the skill set unchanged"
            );
            Ok(())
        }
        Ok(LocalRescanOutcome::Rejected(reason)) => {
            tracing::warn!(
                subsystem = "skills",
                action = "skills.watch",
                reason = ?reason,
                "skills directory change was not applied; the previous skills stay live"
            );
            Err(reason.to_string())
        }
        Err(error) => {
            tracing::warn!(
                subsystem = "skills",
                action = "skills.watch",
                error = %error,
                "skills directory rescan failed"
            );
            Err("the skills could not be rescanned".to_string())
        }
    }
}

/// Whether `path` is the skills directory or inside it.
fn is_under(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

#[cfg(unix)]
mod imp {
    use super::{DEBOUNCE, OnBurst, Path, PathBuf, event_roots, is_under};
    use crate::update_drain::watch_admission::wait_for_admission;
    use labby_runtime::RuntimeDrainSource;
    use notify::{EventKind, RecursiveMode, Watcher as _};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    #[cfg(test)]
    pub(super) fn spawn(
        home: PathBuf,
        root: PathBuf,
        on_burst: OnBurst,
        drain: Option<Arc<dyn RuntimeDrainSource>>,
    ) {
        tokio::spawn(run_owned(
            home,
            root,
            on_burst,
            drain,
            super::CancellationToken::new(),
        ));
    }

    pub(super) async fn run_owned(
        home: PathBuf,
        root: PathBuf,
        on_burst: OnBurst,
        drain: Option<Arc<dyn RuntimeDrainSource>>,
        cancel: super::CancellationToken,
    ) {
        let (tx, mut rx) = mpsc::channel::<()>(1);
        let filter_roots = event_roots(&home, &root);
        let watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
            let Ok(event) = result else { return };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            if event
                .paths
                .iter()
                .any(|path| filter_roots.iter().any(|root| is_under(path, root)))
            {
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
        // The home watch stays for the life of the process: it is what sees
        // `skills/` itself being created, removed, or replaced.
        if let Err(error) = watcher.watch(&home, RecursiveMode::NonRecursive) {
            tracing::warn!(
                subsystem = "skills",
                action = "skills.watch",
                path = %home.display(),
                error = %error,
                "skills directory watcher could not attach; new skills load after a restart"
            );
            return;
        }
        let mut root_watched = attach_root(&mut watcher, false, &root);
        tracing::info!(
            subsystem = "skills",
            action = "skills.watch",
            path = %root.display(),
            "watching the skills directory; added, edited, and removed skills load without a restart"
        );
        // Native watchers do not replay changes made before they attached;
        // one rescan now closes the gap since the startup scan.
        let lease = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                if let Some(source) = &drain { source.mark_unknown(); }
                return;
            }
            lease = wait_for_admission(drain.as_ref()) => lease,
        };
        on_burst(lease).await;
        loop {
            let event = tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                event = rx.recv() => event,
            };
            if event.is_none() {
                break;
            }
            while tokio::time::timeout(DEBOUNCE, rx.recv()).await == Ok(Some(())) {}
            let lease = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    if let Some(source) = &drain { source.mark_unknown(); }
                    break;
                }
                lease = wait_for_admission(drain.as_ref()) => lease,
            };
            root_watched = attach_root(&mut watcher, root_watched, &root);
            on_burst(lease).await;
        }
        // Stop callbacks before checking any last queued change. A native
        // watcher that has not actually released its sender cannot settle.
        drop(watcher);
        while rx.recv().await.is_some() {
            if let Some(source) = &drain {
                source.mark_unknown();
            }
        }
    }

    /// (Re)attach the recursive watch on the skills directory.
    ///
    /// Always detaches first: if the directory was deleted and recreated
    /// within one burst, the old watch is gone even though the path is a
    /// directory again, and only a fresh watch sees later changes. Returns
    /// whether a watch is now attached.
    fn attach_root(watcher: &mut notify::RecommendedWatcher, watched: bool, root: &Path) -> bool {
        if watched {
            // Usually fails only because the directory, and its watch, are gone.
            let _detached = watcher.unwatch(root);
        }
        if !root.is_dir() {
            return false;
        }
        match watcher.watch(root, RecursiveMode::Recursive) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    subsystem = "skills",
                    action = "skills.watch",
                    path = %root.display(),
                    error = %error,
                    "skills directory watch could not attach; retrying on the next change"
                );
                false
            }
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use super::{OnBurst, PathBuf};
    use crate::update_drain::watch_admission::wait_for_admission;
    use labby_runtime::RuntimeDrainSource;
    use std::sync::Arc;
    use std::time::Duration;

    /// Poll interval where no native watcher is built in.
    const POLL: Duration = Duration::from_secs(5);

    pub(super) async fn run_owned(
        _home: PathBuf,
        _root: PathBuf,
        on_burst: OnBurst,
        drain: Option<Arc<dyn RuntimeDrainSource>>,
        cancel: super::CancellationToken,
    ) {
        let mut interval = tokio::time::interval(POLL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                _ = interval.tick() => {}
            }
            let lease = tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                lease = wait_for_admission(drain.as_ref()) => lease,
            };
            on_burst(lease).await;
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Wait until the burst counter passes `seen`, or fail after a while.
    async fn next_burst(count: &AtomicUsize, seen: usize) -> usize {
        for _ in 0..100 {
            let now = count.load(Ordering::SeqCst);
            if now > seen {
                // Let any trailing events of the same burst land.
                tokio::time::sleep(DEBOUNCE * 2).await;
                return count.load(Ordering::SeqCst);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no rescan after a skills directory change");
    }

    fn write(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sees_a_created_replaced_and_edited_skills_directory() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("skills");
        let count = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&count);
        imp::spawn(
            home.path().to_path_buf(),
            root.clone(),
            Box::new(move |_| {
                let counter = Arc::clone(&counter);
                Box::pin(async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                })
            }),
            None,
        );
        // The start-up rescan.
        let seen = next_burst(&count, 0).await;

        // `skills/` does not exist yet: creating it is seen through home.
        write(&root.join("a").join("SKILL.md"));
        let seen = next_burst(&count, seen).await;

        // Edits inside the directory are seen recursively.
        write(&root.join("a").join("notes.md"));
        let seen = next_burst(&count, seen).await;

        // Replace the directory, then edit inside the replacement: the new
        // directory must be watched, not the deleted one.
        std::fs::remove_dir_all(&root).unwrap();
        write(&root.join("b").join("SKILL.md"));
        let seen = next_burst(&count, seen).await;
        write(&root.join("b").join("notes.md"));
        let seen = next_burst(&count, seen).await;

        // Unrelated files beside `skills/` do not trigger a rescan.
        write(&home.path().join("state.sqlite-wal"));
        tokio::time::sleep(DEBOUNCE * 3).await;
        assert_eq!(count.load(Ordering::SeqCst), seen);
    }
}

#[cfg(all(test, unix))]
#[path = "watch_admission_tests.rs"]
mod admission_tests;
