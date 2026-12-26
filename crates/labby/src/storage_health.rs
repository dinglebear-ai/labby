//! Whether the volumes that hold Labby's state still accept writes.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;

use crate::runtime_health::{STATE_STORAGE_UNWRITABLE, SubsystemHealth};

const WATCH_INTERVAL: Duration = Duration::from_secs(15);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_BYTES: usize = 64 * 1024;
/// Below this, configuration saves and database transactions fail or are
/// about to.
const LOW_SPACE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Space {
    pub(crate) available_bytes: u64,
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
    let volume = rustix::fs::statvfs(path)?;
    if volume.f_blocks == 0 {
        return Ok(None);
    }
    let used = volume.f_blocks.saturating_sub(volume.f_bfree);
    let usable = used.saturating_add(volume.f_bavail);
    Ok(Some(Space {
        available_bytes: volume.f_bavail.saturating_mul(volume.f_frsize),
        used_percent: used.saturating_mul(100).div_ceil(usable.max(1)),
        read_only: volume
            .f_flag
            .contains(rustix::fs::StatVfsMountFlags::RDONLY),
    }))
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
    for directory in directories {
        let problem = match space(directory) {
            Ok(space) => match space.and_then(Space::problem) {
                Some(problem) => problem,
                None => continue,
            },
            // Not created yet.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => format!("cannot be checked: {error}"),
        };
        return Some(format!("{} {problem}", directory.display()));
    }
    #[cfg(not(unix))]
    let _ = directories;
    None
}

/// Keep `health` up to date on whether `directories` can take more state.
pub(crate) async fn watch(directories: Vec<PathBuf>, health: Arc<SubsystemHealth>) {
    watch_with(
        Arc::new(move || storage_problem(&directories)),
        WATCH_INTERVAL,
        PROBE_TIMEOUT,
        health,
    )
    .await;
}

async fn watch_with(
    probe: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    interval: Duration,
    timeout: Duration,
    health: Arc<SubsystemHealth>,
) {
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut unanswered = None;
    let mut degraded = false;
    loop {
        ticks.tick().await;
        let mut check = unanswered.take().unwrap_or_else(|| {
            let probe = Arc::clone(&probe);
            on_own_thread(move || probe())
        });
        let problem = match tokio::time::timeout(timeout, &mut check).await {
            Ok(problem) => problem.unwrap_or_default(),
            Err(_) => {
                // Ask again only once this one has answered.
                unanswered = Some(check);
                Some("the volume with Labby's state does not answer".to_owned())
            }
        };
        match problem {
            Some(problem) => {
                if !degraded {
                    tracing::error!(subsystem = "storage", "changes cannot be saved: {problem}");
                }
                health.record_degraded(
                    STATE_STORAGE_UNWRITABLE,
                    format!("changes cannot be saved: {problem}"),
                );
                degraded = true;
            }
            None if degraded => {
                tracing::info!(subsystem = "storage", "state storage accepts writes again");
                health.clear_degraded(STATE_STORAGE_UNWRITABLE);
                degraded = false;
            }
            None => {}
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn a_normal_directory_has_space_and_takes_a_file() {
        let directory = tempfile::tempdir().unwrap();
        if let Some(space) = space(directory.path()).unwrap() {
            assert!(space.used_percent <= 100 && !space.read_only);
        }
        write_probe(directory.path()).unwrap();
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        let missing = directory.path().join("missing");
        assert!(write_probe(&missing).is_err());
        assert_eq!(storage_problem(&[missing]), None);
    }

    #[test]
    fn full_and_read_only_volumes_are_problems() {
        let space = |available_bytes, read_only| Space {
            available_bytes,
            used_percent: 99,
            read_only,
        };
        assert_eq!(space(LOW_SPACE_BYTES, false).problem(), None);
        let full = space(2048, false).problem().unwrap();
        assert!(full.contains("2 KiB free"), "{full}");
        let read_only = space(u64::MAX, true).problem().unwrap();
        assert!(read_only.contains("read-only"), "{read_only}");
    }

    #[tokio::test]
    async fn a_storage_problem_is_a_degradation_until_it_is_over() {
        async fn wait_for(health: &SubsystemHealth, codes: &[&str]) {
            for _ in 0..500 {
                if health.degraded_codes() == codes {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("{:?} is not {codes:?}", health.degraded_codes());
        }
        let answer = Arc::new(Mutex::new(Some("is full".to_owned())));
        let health = Arc::new(SubsystemHealth::default());
        let probe = Arc::clone(&answer);
        let watching = tokio::spawn(watch_with(
            Arc::new(move || probe.lock().unwrap().clone()),
            Duration::from_millis(10),
            Duration::from_millis(100),
            Arc::clone(&health),
        ));
        wait_for(&health, &[STATE_STORAGE_UNWRITABLE]).await;
        assert!(health.degraded_details()[0].1.contains("is full"));
        *answer.lock().unwrap() = None;
        wait_for(&health, &[]).await;
        // A volume that stops answering blocks its probe thread.
        let hanging = answer.lock().unwrap();
        wait_for(&health, &[STATE_STORAGE_UNWRITABLE]).await;
        drop(hanging);
        wait_for(&health, &[]).await;
        watching.abort();
    }
}
