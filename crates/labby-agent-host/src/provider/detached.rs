//! What an agent started outside its process group.
//!
//! A program can leave the group its adapter leads, with `setsid` or as a
//! daemon does, and then no signal to the group reaches it. So each adapter
//! gets a random name in its environment, which everything below it inherits,
//! and once the adapter has stopped, what still carries that name is stopped
//! too. Only Linux shows the environment of other processes in a way that can
//! be relied on. A program that was started without that environment, or that
//! wrote over it, is not found.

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
pub(super) async fn stop(run: &str, grace: Duration) {
    #[cfg(target_os = "linux")]
    {
        let run = run.to_owned();
        let stopping = tokio::task::spawn_blocking(move || linux::stop(&run, grace));
        // The kernel can hold up a look at a process that it holds up.
        let limit = grace + 2 * linux::FORCE;
        if tokio::time::timeout(limit, stopping).await.is_err() {
            tracing::warn!("looking for what a stopped agent left running took too long");
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (run, grace);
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

    pub(super) fn stop(run: &str, grace: Duration) {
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
                        return;
                    }
                }
                // There is no `/proc` to look in.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tracing::debug!(%error, "could not look for what an agent left running");
                    return;
                }
                _ => clear = 0,
            }
            if waited > grace + FORCE {
                let left = found.ok();
                tracing::warn!(?left, "a stopped agent may have left programs running");
                return;
            }
            std::thread::sleep(if clear > 0 { LOOK / 4 } else { LOOK });
        }
    }

    /// Signal each matching process as it is found, before finishing the
    /// scan. Waiting until the end can miss a short-lived process entirely.
    fn carriers(run: &str, mut visit: impl FnMut(Pid)) -> std::io::Result<usize> {
        let mut found = 0;
        for entry in std::fs::read_dir("/proc")? {
            let name = entry?.file_name();
            let pid = name.to_str().and_then(|name| name.parse().ok());
            if let Some(pid) = pid.and_then(Pid::from_raw)
                && carries(pid, run)?
            {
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
mod tests {
    use super::*;

    #[test]
    fn a_nested_adapter_carries_both_names() {
        assert_eq!(run_env(None, "b"), "b");
        assert_eq!(run_env(Some(""), "b"), "b");
        assert_eq!(run_env(Some("a"), "b"), "a,b");
        assert_ne!(new_run(), new_run());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_whole_name_in_its_own_variable_counts() {
        let environ = b"PATH=/bin\0LABBY_AGENT_RUN=aa,bb\0ODD=\xff";
        assert!(linux::names(environ, "aa") && linux::names(environ, "bb"));
        for other in ["a", "b", "aa,bb", "/bin", ""] {
            assert!(!linux::names(environ, other), "{other}");
        }
        assert!(!linux::names(
            b"NOT_LABBY_AGENT_RUN=aa\0LABBY_AGENT_RUN_2=aa",
            "aa"
        ));
        assert!(!linux::names(b"NOTE=LABBY_AGENT_RUN=aa\0", "aa"));
        assert!(!linux::names(b"", "aa"));
    }

    /// Programs that follow one another, each in a session of its own, so that
    /// none is there for long.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_program_that_keeps_starting_itself_again_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let beats = dir.path().join("beats");
        let script = dir.path().join("again.sh");
        let text = "trap '' TERM\necho >> \"$1\"\nsleep 0.03\nsetsid sh \"$0\" \"$1\" &\n";
        std::fs::write(&script, text).unwrap();
        let run = new_run();
        let mut first = tokio::process::Command::new("sh")
            .args([&script, &beats])
            .env(RUN_ENV, &run)
            .spawn()
            .unwrap();
        first.wait().await.unwrap();
        stop(&run, Duration::from_millis(100)).await;
        let count = || std::fs::read(&beats).unwrap().len();
        let seen = count();
        assert!(seen > 1);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(count(), seen, "it goes on");
    }
}
