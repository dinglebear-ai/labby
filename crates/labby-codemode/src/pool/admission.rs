//! Fair admission to the runner capacity.
//!
//! While runners are free every execution starts at once, whoever asks. Once
//! all are taken, a freed one goes to the waiting caller that has the fewest
//! executions running, so a caller that queues many does not make the others
//! wait for all of them.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::oneshot;

/// The subject an execution runs for; `None` for the trusted local operator.
type Caller = Option<String>;

#[derive(Default)]
struct State {
    running: usize,
    running_by_caller: HashMap<Caller, usize>,
    waiting: VecDeque<Waiter>,
    next_id: u64,
}

struct Waiter {
    id: u64,
    caller: Caller,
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
    fn start(&mut self, caller: &Caller) {
        self.running += 1;
        *self.running_by_caller.entry(caller.clone()).or_default() += 1;
    }

    fn finish(&mut self, caller: &Caller) {
        self.running -= 1;
        if let Some(running) = self.running_by_caller.get_mut(caller) {
            *running -= 1;
            if *running == 0 {
                self.running_by_caller.remove(caller);
            }
        }
    }

    /// The first waiter of the caller with the fewest executions running.
    fn next(&mut self) -> Option<Waiter> {
        let index = (0..self.waiting.len()).min_by_key(|index| {
            self.running_by_caller
                .get(&self.waiting[*index].caller)
                .copied()
                .unwrap_or_default()
        })?;
        self.waiting.remove(index)
    }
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

    /// Wait for a runner's worth of capacity for the caller with SUBJECT.
    pub(crate) async fn admit(self: &Arc<Self>, subject: Option<&str>) -> Admission {
        let caller = subject.map(ToOwned::to_owned);
        let (id, admitted) = {
            let mut state = self.lock();
            if state.running < self.capacity {
                state.start(&caller);
                return self.admission(caller);
            }
            let id = state.next_id;
            state.next_id += 1;
            let (admit, admitted) = oneshot::channel();
            state.waiting.push_back(Waiter { id, caller, admit });
            (id, admitted)
        };
        let _waiting = Waiting { queue: self, id };
        admitted
            .await
            .expect("a waiter leaves the queue only admitted or cancelled")
    }

    fn admission(self: &Arc<Self>, caller: Caller) -> Admission {
        Admission {
            queue: Arc::clone(self),
            caller,
        }
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        let next = {
            let mut state = self.queue.lock();
            state.finish(&self.caller);
            // Capacity is free only while nobody waits, so one leaves for each
            // one that finished.
            let next = state.next();
            if let Some(waiter) = &next {
                state.start(&waiter.caller);
            }
            next
        };
        if let Some(Waiter { caller, admit, .. }) = next {
            // Off the lock: an admission its waiter no longer takes comes back
            // here and is dropped, which admits the next one.
            drop(admit.send(self.queue.admission(caller)));
        }
    }
}

#[cfg(test)]
#[path = "admission_tests.rs"]
mod tests;
