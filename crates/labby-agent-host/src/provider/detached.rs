//! What an agent started outside its process group.
//!
//! A program can leave the group its adapter leads, with `setsid` or as a
//! daemon does, and then no signal to the group reaches it. So each adapter
//! gets a random name in its environment, which everything below it inherits,
//! and once the adapter has stopped, what still carries that name is stopped
//! too. Only Linux shows the environment of other processes in a way that can
//! be relied on. A program that was started without that environment, or that
//! wrote over it, is not found.

use crate::host::{UpdateLease, exit_evidence::ScopeObservation};
use std::time::Duration;

/// Environment variable with the names of the adapters a process belongs to,
/// separated by commas. There are several where an agent runs a Labby.
pub(super) const RUN_ENV: &str = "LABBY_AGENT_RUN";

/// A name for one adapter, which no other has.
pub(super) fn new_run() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// What [`RUN_ENV`] is for the adapter `run`, started by a Labby whose own is
/// `outer`: an agent that runs a Labby is the start of that one's agents too.
pub(super) fn run_env(outer: Option<&str>, run: &str) -> String {
    match outer {
        Some(outer) if !outer.is_empty() => format!("{outer},{run}"),
        _ => run.to_owned(),
    }
}

/// Stop every process that carries the name `run`, and wait until none is left:
/// they are asked to end, and after `grace` made to.
pub(super) async fn stop(run: &str, grace: Duration, lease: UpdateLease) -> ScopeObservation {
    #[cfg(target_os = "linux")]
    {
        let run = run.to_owned();
        // The kernel can hold up a look at a process that it holds up.
        let limit = grace + 2 * linux::FORCE;
        observe_cleanup(lease, limit, move || linux::stop(&run, grace)).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (run, grace, lease);
        ScopeObservation::Unknown
    }
}

#[cfg(any(target_os = "linux", test))]
async fn observe_cleanup(
    lease: UpdateLease,
    limit: Duration,
    cleanup: impl FnOnce() -> ScopeObservation + Send + 'static,
) -> ScopeObservation {
    let stopping = tokio::task::spawn_blocking(move || {
        // An OS scan can outlive the bounded caller wait.
        let _lease = lease;
        cleanup()
    });
    match tokio::time::timeout(limit, stopping).await {
        Ok(Ok(observed)) => observed,
        Ok(Err(error)) => {
            tracing::warn!(%error, "looking for what a stopped agent left running failed");
            ScopeObservation::Unknown
        }
        Err(_) => {
            tracing::warn!("looking for what a stopped agent left running took too long");
            ScopeObservation::Unknown
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    use rustix::io::Errno;
    use rustix::process::{Pid, PidfdFlags, Signal, kill_process, pidfd_open, pidfd_send_signal};

    /// How long processes are killed for before the rest is given up on.
    pub(super) const FORCE: Duration = Duration::from_secs(2);

    /// How often to look again.
    const LOOK: Duration = Duration::from_millis(20);

    pub(super) fn stop(run: &str, grace: Duration) -> super::ScopeObservation {
        let start = Instant::now();
        let mut asked = HashSet::new();
        let mut clear = 0;
        loop {
            let waited = start.elapsed();
            let found = carriers(run, |pid| {
                if waited > grace {
                    signal(pid, run, &[Signal::KILL]);
                } else if asked.insert(pid) {
                    // A stopped process acts on the first once it goes on.
                    signal(pid, run, &[Signal::TERM, Signal::CONT]);
                }
            });
            match &found {
                // Recheck after a shorter interval so repeated scans do not
                // coincide with the same point in a child’s restart cycle.
                Ok(0) => {
                    clear += 1;
                    if clear == 4 {
                        return super::ScopeObservation::NoMembersObserved;
                    }
                }
                // There is no `/proc` to look in.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tracing::debug!(%error, "could not look for what an agent left running");
                    return super::ScopeObservation::Unknown;
                }
                _ => clear = 0,
            }
            if waited > grace + FORCE {
                let left = found.ok();
                tracing::warn!(?left, "a stopped agent may have left programs running");
                return super::ScopeObservation::Unknown;
            }
            std::thread::sleep(if clear > 0 { LOOK / 4 } else { LOOK });
        }
    }

    /// Signal each matching process as it is found, before finishing the
    /// scan. Waiting until the end can miss a short-lived process entirely.
    fn carriers(run: &str, mut visit: impl FnMut(Pid)) -> std::io::Result<usize> {
        let mut found = 0;
        // Check recent PIDs first. On a busy host reading older processes'
        // environments can take longer than a short-lived child runs.
        let mut pids = Vec::new();
        for entry in std::fs::read_dir("/proc")? {
            let name = entry?.file_name();
            let pid = name.to_str().and_then(|name| name.parse().ok());
            if let Some(pid) = pid.and_then(Pid::from_raw) {
                pids.push(pid);
            }
        }
        for pid in pids.into_iter().rev() {
            if carries(pid, run)? {
                visit(pid);
                found += 1;
            }
        }
        Ok(found)
    }

    /// Whether the process carries the name `run`. An ended one, a kernel
    /// thread and another user's do not. Fails when Labby has no files left to
    /// look with.
    fn carries(pid: Pid, run: &str) -> std::io::Result<bool> {
        match std::fs::read(format!("/proc/{}/environ", pid.as_raw_nonzero())) {
            Ok(environ) => Ok(names(&environ, run)),
            Err(error) => match Errno::from_io_error(&error) {
                Some(Errno::MFILE | Errno::NFILE) => Err(error),
                _ => Ok(false),
            },
        }
    }

    /// Whether `run` is one of the names in this environment.
    pub(super) fn names(environ: &[u8], run: &str) -> bool {
        environ
            .split(|byte| *byte == 0)
            .filter_map(|entry| entry.strip_prefix(super::RUN_ENV.as_bytes()))
            .filter_map(|rest| rest.strip_prefix(b"="))
            .flat_map(|names| names.split(|byte| *byte == b','))
            .any(|name| name == run.as_bytes())
    }

    /// Signal the process if it carries the name `run` still: its id may have
    /// gone to another one since it was found. The handle stays with the one
    /// that is checked.
    fn signal(pid: Pid, run: &str, signals: &[Signal]) {
        let handle = pidfd_open(pid, PidfdFlags::empty());
        if !carries(pid, run).unwrap_or(false) {
            return;
        }
        for signal in signals {
            let sent = match &handle {
                Ok(handle) => pidfd_send_signal(handle, *signal),
                // A kernel before 5.3, or a sandbox, has no such handles.
                Err(Errno::NOSYS | Errno::PERM) => kill_process(pid, *signal),
                Err(error) => Err(*error),
            };
            if let Err(error) = sent {
                tracing::debug!(%error, "a program an agent started was not signalled");
            }
        }
    }
}

#[cfg(test)]
mod tests;
