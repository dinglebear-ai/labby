//! Identity of the runtime processes a gateway started, and their reaping.
//!
//! A process belongs to the gateway only when the runtime journal proves it:
//! the PID still has the recorded start ticks and still leads the process group
//! the gateway created for it. Command lines are never consulted. Only Linux
//! exposes that identity, so nothing is signalled elsewhere.

use super::PersistedGatewayRuntimeEntry;
#[cfg(unix)]
use crate::process::unix;

/// A live process this installation's gateway started and may signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OwnedProcess {
    pid: u32,
    start_ticks: u64,
}

impl OwnedProcess {
    pub(super) const fn pid(&self) -> u32 {
        self.pid
    }
}

/// One coherent read of the identity fields in `/proc/<pid>/stat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessIdentity {
    parent: u32,
    group: u32,
    start_ticks: u64,
}

/// `comm` may contain spaces and parentheses; the fields after the final `)`
/// begin with the state. A zombie has already stopped, so it has no identity.
#[cfg(any(target_os = "linux", test))]
fn parse_process_identity(stat: &str) -> Option<ProcessIdentity> {
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    if matches!(fields.next()?, "Z" | "X") {
        return None;
    }
    Some(ProcessIdentity {
        parent: fields.next()?.parse().ok()?,
        group: fields.next()?.parse().ok()?,
        start_ticks: fields.nth(16)?.parse().ok()?,
    })
}

#[cfg(target_os = "linux")]
fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    parse_process_identity(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// Record who ENTRY's process is while this gateway is still its parent.
///
/// A registered runtime whose child already exited can leave a PID that now
/// names somebody else's process; that one is not a child of this gateway, so
/// it gets no identity and cleanup will never signal it.
#[cfg(target_os = "linux")]
pub(super) fn record_process_identity(entry: &mut PersistedGatewayRuntimeEntry) {
    let gateway = std::process::id();
    let identity = process_identity(entry.pid).filter(|identity| identity.parent == gateway);
    entry.process_start_ticks = identity.map(|identity| identity.start_ticks);
    entry.gateway_pid = identity.map(|_| gateway);
}

#[cfg(not(target_os = "linux"))]
pub(super) fn record_process_identity(_entry: &mut PersistedGatewayRuntimeEntry) {}

#[cfg(target_os = "linux")]
pub(super) fn persisted_runtime_process_still_matches(
    entry: &PersistedGatewayRuntimeEntry,
) -> bool {
    process_identity(entry.pid).is_some_and(|identity| {
        entry
            .process_start_ticks
            .is_none_or(|ticks| ticks == identity.start_ticks)
            && entry.pgid.is_none_or(|group| group == identity.group)
    })
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(super) fn persisted_runtime_process_still_matches(
    entry: &PersistedGatewayRuntimeEntry,
) -> bool {
    unix::pid_is_alive(entry.pid)
}

#[cfg(not(unix))]
pub(super) fn persisted_runtime_process_still_matches(
    _entry: &PersistedGatewayRuntimeEntry,
) -> bool {
    false
}

/// Whether a journaled process that is no longer registered is a leftover the
/// operator can clean up. On Linux this is exactly what cleanup would signal.
#[cfg(target_os = "linux")]
pub(super) fn runtime_is_stale(entry: &PersistedGatewayRuntimeEntry) -> bool {
    OwnedProcess::reapable(entry).is_some()
}

#[cfg(not(target_os = "linux"))]
pub(super) const fn runtime_is_stale(_entry: &PersistedGatewayRuntimeEntry) -> bool {
    true
}

#[cfg(target_os = "linux")]
impl OwnedProcess {
    /// The process behind ENTRY when this gateway may stop it: the recorded
    /// identity still holds, the process leads its own group, and the gateway
    /// that started it is either this one or gone. Another running gateway on
    /// the same installation keeps its children.
    pub(super) fn reapable(entry: &PersistedGatewayRuntimeEntry) -> Option<Self> {
        let this = std::process::id();
        let gateway = entry.gateway_pid?;
        let start_ticks = entry.process_start_ticks?;
        let identity = process_identity(entry.pid)?;
        let ours = identity.start_ticks == start_ticks && identity.group == entry.pid;
        let in_use = identity.parent == gateway && gateway != this;
        // A gateway launched from inside an old runtime must not stop itself.
        let contains_this = unix::process_group_id(this) == Some(entry.pid)
            || unix::process_has_ancestor(this, entry.pid);
        (ours && !in_use && !contains_this).then_some(Self {
            pid: entry.pid,
            start_ticks,
        })
    }

    /// Descendants of ROOTS that left their root's process group, which the
    /// group signal does not reach.
    pub(super) fn detached_descendants(roots: &[Self]) -> Vec<Self> {
        if roots.is_empty() {
            return Vec::new();
        }
        let processes: std::collections::BTreeMap<u32, ProcessIdentity> =
            std::fs::read_dir("/proc")
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
                .filter_map(|pid| Some((pid, process_identity(pid)?)))
                .collect();
        // The snapshot is not atomic; bound the walk so an inconsistent parent
        // chain cannot loop.
        let ancestors = |pid: u32| {
            std::iter::successors(Some(pid), |pid| {
                processes.get(pid).map(|identity| identity.parent)
            })
            .take(processes.len() + 1)
            .take_while(|pid| *pid != 0)
        };
        let kept: std::collections::BTreeSet<u32> = ancestors(std::process::id()).collect();
        processes
            .iter()
            .filter(|(pid, identity)| {
                !kept.contains(pid)
                    && !roots.iter().any(|root| root.pid == identity.group)
                    && ancestors(**pid)
                        .any(|ancestor| roots.iter().any(|root| root.pid == ancestor))
            })
            .map(|(pid, identity)| Self {
                pid: *pid,
                start_ticks: identity.start_ticks,
            })
            .collect()
    }

    fn is_current(&self) -> bool {
        process_identity(self.pid).is_some_and(|identity| identity.start_ticks == self.start_ticks)
    }
}

#[cfg(not(target_os = "linux"))]
impl OwnedProcess {
    pub(super) const fn reapable(_entry: &PersistedGatewayRuntimeEntry) -> Option<Self> {
        None
    }

    pub(super) const fn detached_descendants(_roots: &[Self]) -> Vec<Self> {
        Vec::new()
    }
}

/// SIGKILL each root's process group, then each detached descendant. Returns
/// how many of each were signalled.
#[cfg(target_os = "linux")]
pub(super) fn reap_owned_processes(
    roots: &[OwnedProcess],
    detached: &[OwnedProcess],
) -> (usize, usize) {
    let signal = |processes: &[OwnedProcess], terminate: fn(u32) -> nix::Result<()>| {
        processes
            .iter()
            .filter(|process| {
                process.is_current()
                    && terminate(process.pid)
                        .inspect_err(|error| {
                            tracing::warn!(
                                surface = "dispatch",
                                service = "gateway",
                                action = "gateway.cleanup.signal_failed",
                                pid = process.pid,
                                error = %error,
                                "gateway cleanup could not stop an owned process"
                            );
                        })
                        .is_ok()
            })
            .count()
    };
    (
        signal(roots, unix::terminate_process_group_sigkill),
        signal(detached, unix::terminate_sigkill),
    )
}

#[cfg(not(target_os = "linux"))]
pub(super) const fn reap_owned_processes(
    _roots: &[OwnedProcess],
    _detached: &[OwnedProcess],
) -> (usize, usize) {
    (0, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_identity_handles_parentheses_in_command() {
        assert_eq!(
            parse_process_identity(
                "12 (worker (old)) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 12345 20"
            ),
            Some(ProcessIdentity {
                parent: 1,
                group: 2,
                start_ticks: 12345
            })
        );
        assert_eq!(
            parse_process_identity(
                "12 (worker) Z 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 12345 20"
            ),
            None,
            "a zombie is no longer running"
        );
        assert_eq!(parse_process_identity("incomplete"), None);
        assert_eq!(parse_process_identity("1 (x) S 1 2"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn persisted_runtime_rejects_pid_reuse_by_process_start_identity() {
        let pid = std::process::id();
        let identity = process_identity(pid).expect("test process identity");
        let base = PersistedGatewayRuntimeEntry {
            upstream: "fixture".to_string(),
            pid,
            pgid: Some(identity.group),
            started_at_epoch_secs: None,
            process_start_ticks: Some(identity.start_ticks),
            observed_at_epoch_secs: 0,
            gateway_pid: None,
            origin: None,
            owner: None,
            transport: Some("stdio".to_string()),
            target: None,
        };

        assert!(persisted_runtime_process_still_matches(&base));

        let reused = PersistedGatewayRuntimeEntry {
            process_start_ticks: Some(identity.start_ticks.saturating_add(1)),
            ..base.clone()
        };
        assert!(
            !persisted_runtime_process_still_matches(&reused),
            "a recycled PID must not inherit an older runtime's ownership"
        );

        let legacy = PersistedGatewayRuntimeEntry {
            process_start_ticks: None,
            ..base
        };
        assert!(
            persisted_runtime_process_still_matches(&legacy),
            "legacy runtime journals remain backward compatible until rewritten"
        );
        assert_eq!(
            OwnedProcess::reapable(&legacy),
            None,
            "a journal row without a full identity is observed, never signalled"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_child_of_this_gateway_gets_a_recorded_identity() {
        let mut entry: PersistedGatewayRuntimeEntry =
            serde_json::from_value(serde_json::json!({"upstream": "fixture", "pid": 1}))
                .expect("minimal journal row");
        entry.process_start_ticks = Some(7);
        entry.gateway_pid = Some(7);
        record_process_identity(&mut entry);
        assert_eq!((entry.process_start_ticks, entry.gateway_pid), (None, None));
    }
}
