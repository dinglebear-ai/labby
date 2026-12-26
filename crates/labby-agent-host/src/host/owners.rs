//! Caps and the creation storm breaker, as Labby's retired ACP registry had
//! them after its orphaned-process incident: a hard cap on running adapters,
//! a breaker on bursts of new sessions, and an idle reaper that stops
//! adapters nobody is using.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Host limits. The defaults are the retired registry's, but for the two
/// counts, which were 20 and 10 there: this host runs every session.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Most sessions with a running adapter at once.
    pub max_running_sessions: usize,
    /// Most new sessions inside [`Self::storm_window`].
    pub storm_max_creations: usize,
    /// The window of the creation breaker.
    pub storm_window: Duration,
    /// An adapter with no turn and no subscribers is stopped once its last
    /// activity is this long ago.
    pub idle_timeout: Duration,
    /// A terminal a client holds and nobody watches is closed after this long.
    pub terminal_timeout: Duration,
    /// How often the reaper looks.
    pub reap_interval: Duration,
    /// Replay ring bound by action count.
    pub replay_actions: usize,
    /// Replay ring bound by encoded bytes.
    pub replay_bytes: usize,
    /// Disconnected clients remembered for replay and dedupe.
    pub client_records: usize,
    /// Recent `clientSeq` values kept per client for dedupe.
    pub dedupe_window: usize,
    /// Default and largest `listSessions` page.
    pub list_sessions: usize,
    /// Messages queued for one connection before it is dropped as too slow.
    pub outbound_queue: usize,
    /// The bytes of those messages before it is dropped as too slow, besides
    /// answers. While more answers than this wait, its requests wait too.
    pub outbound_bytes: usize,
    /// How long a disconnected client stays among a session's active clients.
    pub active_client_grace: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_running_sessions: 100,
            storm_max_creations: 60,
            storm_window: Duration::from_mins(1),
            idle_timeout: Duration::from_mins(30),
            terminal_timeout: Duration::from_mins(30),
            reap_interval: Duration::from_mins(5),
            replay_actions: 4096,
            replay_bytes: 16 << 20,
            client_records: 1024,
            dedupe_window: 256,
            list_sessions: 100,
            outbound_queue: 4096,
            outbound_bytes: 16 << 20,
            active_client_grace: Duration::from_secs(30),
        }
    }
}

/// Counts recent session creations; trips when a burst passes the limit.
#[derive(Debug, Default)]
pub(super) struct StormBreaker {
    recent: Mutex<VecDeque<Instant>>,
}

impl StormBreaker {
    /// Record a creation for a run that can wait, or say there is no room.
    /// `spare` leaves half of the window to people.
    pub(super) fn admit_quietly(&self, limits: &Limits, spare: bool) -> bool {
        let most = limits.storm_max_creations;
        let most = if spare { (most / 2).max(1) } else { most };
        self.record(limits, most).is_ok()
    }

    /// Record a creation unless the window has `most`; `Err` says how many.
    fn record(&self, limits: &Limits, most: usize) -> Result<(), usize> {
        let mut recent = self
            .recent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        recent.retain(|at| now.duration_since(*at) < limits.storm_window);
        if recent.len() >= most {
            return Err(recent.len());
        }
        recent.push_back(now);
        Ok(())
    }

    /// Record a creation, or refuse it when the window is full.
    pub(super) fn admit(&self, limits: &Limits) -> Result<(), String> {
        self.record(limits, limits.storm_max_creations)
            .map_err(|recent| {
                tracing::error!(
                    surface = "agent_host",
                    action = "session.create",
                    creations_in_window = recent,
                    "agent session creation storm, refusing new sessions"
                );
                format!(
                    "{recent} sessions were created in the last {}s; wait before creating more",
                    limits.storm_window.as_secs()
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breaker_trips_inside_the_window() {
        let limits = Limits {
            storm_max_creations: 2,
            ..Limits::default()
        };
        let breaker = StormBreaker::default();
        assert!(breaker.admit(&limits).is_ok());
        assert!(breaker.admit(&limits).is_ok());
        assert!(breaker.admit(&limits).is_err());
        let open = Limits {
            storm_window: Duration::ZERO,
            ..limits
        };
        assert!(breaker.admit(&open).is_ok());
    }
}
