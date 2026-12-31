//! Fair admission to the runner capacity.
//!
//! While runners are free every execution starts at once, whoever asks. Once
//! all are taken, a freed one goes to the waiting caller that has the fewest
//! executions running, so a caller that queues many does not make the others
//! wait for all of them.
//!
//! An execution that goes first (`LABBY_CODE_MODE_PRIORITY_CLIENTS`) passes every
//! other waiting one, and once one was seen the others leave it a few runners
//! free: VML's issue pages stood behind long commands of other clients.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::oneshot;

/// The subject an execution runs for; `None` for the trusted local operator.
type Caller = Option<String>;

#[derive(Default)]
struct State {
    running: usize,
    /// Those of RUNNING that do not go first.
    ordinary: usize,
    /// An execution that goes first was seen, so the others leave it room.
    first_seen: bool,
    running_by_caller: HashMap<Caller, usize>,
    waiting: VecDeque<Waiter>,
    next_id: u64,
}

struct Waiter {
    id: u64,
    caller: Caller,
    first: bool,
    admit: oneshot::Sender<Admission>,
}

pub(crate) struct AdmissionQueue {
    capacity: usize,
    state: Mutex<State>,
}

/// One admitted execution. Dropping it admits the next one.
pub(crate) struct Admission {
    queue: Arc<AdmissionQueue>,
    caller: Caller,
    first: bool,
}

/// Leaves the queue when its owner stops waiting.
struct Waiting<'a> {
    queue: &'a AdmissionQueue,
    id: u64,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.queue
            .lock()
            .waiting
            .retain(|waiter| waiter.id != self.id);
    }
}

impl State {
    /// Whether an execution can start, now or when a waiting one is chosen.
    fn has_room(&self, capacity: usize, first: bool) -> bool {
        let kept = if self.first_seen {
            kept_for_first(capacity)
        } else {
            0
        };
        self.running < capacity && (first || self.ordinary < capacity - kept)
    }

    fn start(&mut self, caller: &Caller, first: bool) {
        self.running += 1;
        self.ordinary += usize::from(!first);
        *self.running_by_caller.entry(caller.clone()).or_default() += 1;
    }

    fn finish(&mut self, caller: &Caller, first: bool) {
        self.running -= 1;
        self.ordinary -= usize::from(!first);
        if let Some(running) = self.running_by_caller.get_mut(caller) {
            *running -= 1;
            if *running == 0 {
                self.running_by_caller.remove(caller);
            }
        }
    }

    /// The first waiter that goes first, else that of the caller with the
    /// fewest executions running.
    fn next(&mut self, capacity: usize) -> Option<Waiter> {
        let index = (0..self.waiting.len())
            .filter(|index| self.has_room(capacity, self.waiting[*index].first))
            .min_by_key(|index| {
                let waiter = &self.waiting[*index];
                let running = self.running_by_caller.get(&waiter.caller);
                (!waiter.first, running.copied().unwrap_or_default())
            })?;
        self.waiting.remove(index)
    }
}

/// The part of LIMIT that only executions that go first may take.
#[must_use]
pub fn kept_for_first(limit: usize) -> usize {
    (limit / 8).max(1).min(limit.saturating_sub(1))
}

impl AdmissionQueue {
    pub(crate) fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            capacity,
            state: Mutex::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait for a runner's worth of capacity for the caller with SUBJECT, ahead
    /// of the others when its execution goes FIRST.
    pub(crate) async fn admit(self: &Arc<Self>, subject: Option<&str>, first: bool) -> Admission {
        let caller = subject.map(ToOwned::to_owned);
        let (id, admitted) = {
            let mut state = self.lock();
            state.first_seen |= first;
            if state.has_room(self.capacity, first) {
                state.start(&caller, first);
                return self.admission(caller, first);
            }
            let id = state.next_id;
            state.next_id += 1;
            let (admit, admitted) = oneshot::channel();
            state.waiting.push_back(Waiter {
                id,
                caller,
                first,
                admit,
            });
            (id, admitted)
        };
        let _waiting = Waiting { queue: self, id };
        admitted
            .await
            .expect("a waiter leaves the queue only admitted or cancelled")
    }

    fn admission(self: &Arc<Self>, caller: Caller, first: bool) -> Admission {
        Admission {
            queue: Arc::clone(self),
            caller,
            first,
        }
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        let next = {
            let mut state = self.queue.lock();
            state.finish(&self.caller, self.first);
            // A waiter has room only once another finishes, so at most one
            // leaves for each one that finished.
            let next = state.next(self.queue.capacity);
            if let Some(waiter) = &next {
                state.start(&waiter.caller, waiter.first);
            }
            next
        };
        if let Some(Waiter {
            caller,
            first,
            admit,
            ..
        }) = next
        {
            // Off the lock: an admission its waiter no longer takes comes back
            // here and is dropped, which admits the next one.
            drop(admit.send(self.queue.admission(caller, first)));
        }
    }
}

#[cfg(test)]
#[path = "admission_tests.rs"]
mod tests;
