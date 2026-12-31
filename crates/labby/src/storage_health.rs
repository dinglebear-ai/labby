//! Whether the volumes that hold Labby's state still accept writes.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::runtime_health::{STATE_STORAGE_UNWRITABLE, SubsystemHealth};

mod owner;
pub(crate) use owner::StorageWatchOwner;

const WATCH_INTERVAL: Duration = Duration::from_secs(15);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_BYTES: usize = 64 * 1024;
/// Below this, configuration saves and database transactions fail or are
/// about to.
const LOW_SPACE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Space {
    pub(crate) available_bytes: u64,
    // Only the Stash budget, which is Linux only, reads this.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) total_bytes: u64,
    /// As `df` shows it: rounded up, without the blocks reserved for root.
    pub(crate) used_percent: u64,
    read_only: bool,
}

impl Space {
    fn problem(self) -> Option<String> {
        if self.read_only {
            Some("is on a read-only volume".to_owned())
        } else if self.available_bytes < LOW_SPACE_BYTES {
            Some(format!(
                "is on a full volume ({} KiB free)",
                self.available_bytes / 1024
            ))
        } else {
            None
        }
    }
}

/// Space on the volume that holds `path`; `None` when the volume does not say,
/// as some network and pooled file systems do.
#[cfg(unix)]
pub(crate) fn space(path: &Path) -> io::Result<Option<Space>> {
    Ok(space_of(&rustix::fs::statvfs(path)?))
}

/// Like [`space`], for a directory that is already open.
#[cfg(target_os = "linux")]
pub(crate) fn space_at(directory: &std::fs::File) -> io::Result<Option<Space>> {
    Ok(space_of(&rustix::fs::fstatvfs(directory)?))
}

#[cfg(unix)]
fn space_of(volume: &rustix::fs::StatVfs) -> Option<Space> {
    if volume.f_blocks == 0 {
        return None;
    }
    let used = volume.f_blocks.saturating_sub(volume.f_bfree);
    let usable = used.saturating_add(volume.f_bavail);
    Some(Space {
        available_bytes: volume.f_bavail.saturating_mul(volume.f_frsize),
        total_bytes: volume.f_blocks.saturating_mul(volume.f_frsize),
        used_percent: used.saturating_mul(100).div_ceil(usable.max(1)),
        read_only: volume
            .f_flag
            .contains(rustix::fs::StatVfsMountFlags::RDONLY),
    })
}

/// Write a nameless temporary file in `directory` and wait until it is stored.
pub(crate) fn write_probe(directory: &Path) -> io::Result<()> {
    let mut file = tempfile::tempfile_in(directory)?;
    file.write_all(&[1; PROBE_BYTES])?;
    file.sync_all()
}

/// Run `probe` on its own thread, because an unreachable network volume can
/// block it for good. Dropping the receiver leaves the thread behind.
pub(crate) fn on_own_thread<T: Send + 'static>(
    probe: impl FnOnce() -> T + Send + 'static,
) -> oneshot::Receiver<T> {
    let (done, result) = oneshot::channel();
    std::thread::spawn(move || drop(done.send(probe())));
    result
}

/// Why `directories` cannot take more state, from free space alone. This runs
/// for as long as the server does, so it must not wake a sleeping disk.
fn storage_problem(directories: &[PathBuf]) -> Option<String> {
    #[cfg(unix)]
    {
        storage_problem_with(directories, false, space)
    }
    #[cfg(not(unix))]
    {
        let _ = directories;
        None
    }
}

/// The normal watch permits not-yet-created directories and volumes that
/// don't expose space statistics. Candidate readiness cannot infer a valid
/// observation from either of those cases.
#[cfg(unix)]
fn storage_problem_with(
    directories: &[PathBuf],
    strict: bool,
    observe: impl Fn(&Path) -> io::Result<Option<Space>>,
) -> Option<String> {
    if strict && directories.is_empty() {
        return Some("no state storage directories were selected".to_owned());
    }
    for directory in directories {
        let problem = match observe(directory) {
            Ok(Some(space)) => match space.problem() {
                Some(problem) => problem,
                None => continue,
            },
            Ok(None) if !strict => continue,
            Ok(None) => "does not report available space".to_owned(),
            // The normal watch can encounter directories not created yet.
            Err(error) if !strict && error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => format!("cannot be checked: {error}"),
        };
        return Some(format!("{} {problem}", directory.display()));
    }
    None
}

// Strict observation is used before fenced candidate initialization.
#[cfg(unix)]
fn strict_storage_problem(directories: &[PathBuf]) -> Option<String> {
    // Canonical identity and directory existence are part of the actual
    // blocking probe, not an unowned preflight on the async caller.
    for directory in directories {
        if !directory.is_dir() || std::fs::canonicalize(directory).ok().as_ref() != Some(directory)
        {
            return Some("candidate covered storage directory unavailable".to_owned());
        }
    }
    storage_problem_with(directories, true, space)
}

/// Retain both the OS worker and its source lease. A caller timeout is just
/// a bounded observation; it is not cancellation of the blocking filesystem
/// call. Never infer success from a dropped sender.
struct OwnedProbe<T> {
    result: oneshot::Receiver<T>,
    thread: Option<std::thread::JoinHandle<()>>,
    lease: Option<Arc<dyn RuntimeDrainLease>>,
}

impl<T: Send + 'static> OwnedProbe<T> {
    fn start(
        probe: impl FnOnce() -> T + Send + 'static,
        lease: Option<Arc<dyn RuntimeDrainLease>>,
    ) -> io::Result<Self> {
        let (done, result) = oneshot::channel();
        let worker_lease = lease.clone();
        let thread = std::thread::Builder::new()
            .name("labby-storage-probe".to_owned())
            .spawn(move || {
                // If a buggy caller loses the owner, the worker still holds
                // admission until it actually returns. The owner's copy
                // lasts until it joins this process-local thread.
                let _worker_lease = worker_lease;
                let result = probe();
                drop(done.send(result));
            })?;
        Ok(Self {
            result,
            thread: Some(thread),
            lease,
        })
    }

    async fn finish(&mut self) -> Result<T, String> {
        let result = (&mut self.result).await;
        // The blocking operation has returned (or its sender was unwound).
        // Join this already-terminal worker before releasing its ownership.
        if let Some(thread) = self.thread.take() {
            let joined = thread.join();
            drop(self.lease.take());
            joined.map_err(|_| "storage probe worker exited unexpectedly".to_owned())?;
        }
        result.map_err(|_| "storage probe returned no observation".to_owned())
    }
}

impl<T> Drop for OwnedProbe<T> {
    fn drop(&mut self) {
        if self.thread.is_some() {
            tracing::warn!(
                subsystem = "storage",
                "storage probe owner dropped without joining; settlement unknown"
            );
        }
    }
}

/// Strict observation for a fenced candidate's selected local state volumes.
/// The caller must retain this handle through a timeout and settle it before
/// claiming the probe stopped. This does not prove write permission or
/// replace the ordinary persistence/runtime readiness checks.
#[cfg(unix)]
#[must_use = "retain the probe until its actual worker settles"]
pub(crate) struct CandidateStorageProbe {
    probe: Option<OwnedProbe<Option<String>>>,
    observation: Option<Result<(), String>>,
    deadline: tokio::time::Instant,
}

#[cfg(unix)]
impl CandidateStorageProbe {
    pub(crate) fn start(directories: Vec<PathBuf>) -> io::Result<Self> {
        Self::start_with(move || strict_storage_problem(&directories), PROBE_TIMEOUT)
    }

    fn start_with(
        probe: impl FnOnce() -> Option<String> + Send + 'static,
        timeout: Duration,
    ) -> io::Result<Self> {
        Ok(Self {
            probe: Some(OwnedProbe::start(probe, None)?),
            observation: None,
            deadline: tokio::time::Instant::now() + timeout,
        })
    }

    /// Bounded readiness observation. A late result can settle ownership but
    /// never promote a probe that missed its observation deadline to ready.
    pub(crate) async fn observe(&mut self) -> Result<(), String> {
        if let Some(observation) = &self.observation {
            return observation.clone();
        }
        if tokio::time::Instant::now() >= self.deadline {
            let observation = Err("state storage observation timed out".to_owned());
            self.observation = Some(observation.clone());
            return observation;
        }
        let result = match self.probe.as_mut() {
            Some(probe) => tokio::time::timeout_at(self.deadline, probe.finish()).await,
            None => return Err("storage probe observation unavailable".to_owned()),
        };
        let observation = match result {
            Ok(result) => {
                self.probe = None;
                if tokio::time::Instant::now() >= self.deadline {
                    Err("state storage observation timed out".to_owned())
                } else {
                    result.and_then(|problem| match problem {
                        Some(problem) => Err(problem),
                        None => Ok(()),
                    })
                }
            }
            Err(_) => Err("state storage observation timed out".to_owned()),
        };
        self.observation = Some(observation.clone());
        observation
    }

    /// Wait for actual OS-worker settlement. May wait indefinitely on an
    /// unreachable volume. A caller may bound its own wait by reference but
    /// must retain the owner, and cannot claim the probe has finished.
    #[cfg(test)]
    pub(crate) async fn settle(&mut self) {
        if let Some(probe) = self.probe.as_mut() {
            drop(probe.finish().await);
            self.probe = None;
        }
    }
}

/// Run under the daemon's owned worker lifetime. Cancellation stops new
/// probes; an already admitted blocking probe keeps its lease and is joined
/// rather than silently dropped. A nonresponding OS call cannot be interrupted.
pub(crate) async fn watch_owned(
    directories: Vec<PathBuf>,
    health: Arc<SubsystemHealth>,
    cancel: CancellationToken,
    source: Option<Arc<dyn RuntimeDrainSource>>,
) {
    watch_with(
        Arc::new(move || storage_problem(&directories)),
        WATCH_INTERVAL,
        PROBE_TIMEOUT,
        health,
        cancel,
        source,
    )
    .await;
}

async fn watch_with(
    probe: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    interval: Duration,
    timeout: Duration,
    health: Arc<SubsystemHealth>,
    cancel: CancellationToken,
    source: Option<Arc<dyn RuntimeDrainSource>>,
) {
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut unanswered: Option<OwnedProbe<Option<String>>> = None;
    let mut degraded = false;
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            _ = ticks.tick() => {}
        }
        if unanswered.is_none() {
            if cancel.is_cancelled() {
                break;
            }
            let lease = if let Some(source) = &source {
                let Some(lease) = source.enter() else {
                    continue;
                };
                Some(lease)
            } else {
                None
            };
            let probe = Arc::clone(&probe);
            match OwnedProbe::start(move || probe(), lease) {
                Ok(check) => unanswered = Some(check),
                Err(error) => {
                    report_problem(
                        &health,
                        &mut degraded,
                        Some(format!("state storage check could not start: {error}")),
                    );
                    continue;
                }
            }
        }
        let Some(check) = unanswered.as_mut() else {
            continue;
        };
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => break,
            result = tokio::time::timeout(timeout, check.finish()) => result,
        };
        let problem = match result {
            Ok(Ok(problem)) => {
                unanswered = None;
                problem
            }
            Ok(Err(error)) => {
                unanswered = None;
                if let Some(source) = &source {
                    source.mark_unknown();
                }
                Some(error)
            }
            Err(_) => {
                // The same probe, including its source lease, remains owned.
                if let Some(source) = &source {
                    source.mark_unknown();
                }
                Some("the volume with Labby's state does not answer".to_owned())
            }
        };
        report_problem(&health, &mut degraded, problem);
    }
    if let Some(mut check) = unanswered {
        // No new probe and no false quiescence. The supervisor may bound its
        // observation of this worker, but a timeout is not its settlement.
        if let Some(source) = &source {
            source.mark_unknown();
        }
        drop(check.finish().await);
    }
}

fn report_problem(health: &SubsystemHealth, degraded: &mut bool, problem: Option<String>) {
    match problem {
        Some(problem) => {
            if !*degraded {
                tracing::error!(subsystem = "storage", "changes cannot be saved: {problem}");
            }
            health.record_degraded(
                STATE_STORAGE_UNWRITABLE,
                format!("changes cannot be saved: {problem}"),
            );
            *degraded = true;
        }
        None if *degraded => {
            tracing::info!(subsystem = "storage", "state storage accepts writes again");
            health.clear_degraded(STATE_STORAGE_UNWRITABLE);
            *degraded = false;
        }
        None => {}
    }
}

#[cfg(all(test, unix))]
mod tests;
