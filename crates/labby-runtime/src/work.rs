//! What this process is doing right now, for an update that waits its turn.
//!
//! Each piece of work holds a [`Work`] from its start to its end, wherever it
//! runs. An update asks [`running`] and stops the process when nothing is
//! counted. The counts are process-wide, because the work of one Labby starts
//! in several crates that share no other state.
//!
//! Something that only waits for others, such as an open event stream, is not
//! work: it never ends by itself, so an update that waited for it would never
//! come.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The kinds of work that an update waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A request that is being answered.
    Request,
    /// A Code Mode script, also one that runs in the background.
    Script,
    /// An operation of a Claude, Codex or other agent, such as a turn.
    Agent,
    /// A delivery of an event to a webhook.
    Delivery,
    /// A command that runs in the foreground of a terminal.
    Terminal,
}

const KINDS: [Kind; 5] = [
    Kind::Request,
    Kind::Script,
    Kind::Agent,
    Kind::Delivery,
    Kind::Terminal,
];
static COUNTS: [AtomicUsize; KINDS.len()] = [const { AtomicUsize::new(0) }; KINDS.len()];

/// One piece of work, over once this is dropped.
#[derive(Debug)]
#[must_use = "the work counts as over once this is dropped"]
pub struct Work(Kind);

/// Count work of `kind` from now on.
pub fn begin(kind: Kind) -> Work {
    COUNTS[kind as usize].fetch_add(1, Ordering::AcqRel);
    Work(kind)
}

impl Drop for Work {
    fn drop(&mut self) {
        COUNTS[self.0 as usize].fetch_sub(1, Ordering::AcqRel);
    }
}

type Probe = Box<dyn Fn() -> bool + Send>;
static NEXT_PROBE: AtomicU64 = AtomicU64::new(0);
static PROBES: Mutex<BTreeMap<u64, Probe>> = Mutex::new(BTreeMap::new());

fn probes() -> MutexGuard<'static, BTreeMap<u64, Probe>> {
    PROBES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An open terminal, looked at only when somebody asks.
#[derive(Debug)]
#[must_use = "the terminal is no longer looked at once this is dropped"]
pub struct Watched(u64);

/// Count a terminal as work while `busy` says so.
pub fn watch(busy: impl Fn() -> bool + Send + 'static) -> Watched {
    let id = NEXT_PROBE.fetch_add(1, Ordering::Relaxed);
    probes().insert(id, Box::new(busy));
    Watched(id)
}

impl Drop for Watched {
    fn drop(&mut self) {
        probes().remove(&self.0);
    }
}

/// How much of each kind runs now. Kinds with nothing running are left out.
pub fn running() -> BTreeMap<Kind, usize> {
    let terminals = probes().values().filter(|busy| busy()).count();
    let mut running = BTreeMap::new();
    for kind in KINDS {
        let mut count = COUNTS[kind as usize].load(Ordering::Acquire);
        if kind == Kind::Terminal {
            count += terminals;
        }
        if count > 0 {
            running.insert(kind, count);
        }
    }
    running
}

#[cfg(test)]
mod tests;
