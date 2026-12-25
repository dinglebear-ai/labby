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
mod tests {
    use futures::FutureExt as _;

    use super::*;

    fn running(queue: &AdmissionQueue) -> (usize, usize, usize) {
        let state = queue.lock();
        (
            state.running,
            state.running_by_caller.len(),
            state.waiting.len(),
        )
    }

    #[tokio::test]
    async fn a_lone_caller_uses_the_whole_capacity() {
        let queue = AdmissionQueue::new(3);
        let held: Vec<_> = (0..3)
            .map(|_| queue.admit(Some("only")).now_or_never().expect("free"))
            .collect();
        assert!(queue.admit(Some("only")).now_or_never().is_none());
        assert_eq!(running(&queue), (3, 1, 0), "the abandoned wait is gone");
        drop(held);
        assert_eq!(running(&queue), (0, 0, 0), "finished callers are forgotten");
    }

    #[tokio::test]
    async fn a_freed_runner_goes_to_the_caller_with_the_fewest_running() {
        let queue = AdmissionQueue::new(3);
        let mut held: Vec<_> = (0..3)
            .map(|_| queue.admit(Some("busy")).now_or_never().unwrap())
            .collect();
        let mut queued: Vec<_> = (0..20)
            .map(|_| Box::pin(queue.admit(Some("busy"))))
            .collect();
        for wait in &mut queued {
            assert!(futures::poll!(wait).is_pending());
        }
        let mut other = Box::pin(queue.admit(Some("other")));
        let mut operator = Box::pin(queue.admit(None));
        assert!(futures::poll!(&mut other).is_pending());
        assert!(futures::poll!(&mut operator).is_pending());

        drop(held.pop());
        let other = other.now_or_never().expect("first in turn");
        drop(held.pop());
        let operator = operator.now_or_never().expect("second in turn");
        assert!(futures::poll!(&mut queued[0]).is_pending());

        // With nobody else waiting, the queue goes on in order.
        drop(other);
        let next = queued.remove(0).now_or_never().expect("oldest first");
        assert!(futures::poll!(&mut queued[0]).is_pending());
        drop((next, operator, held, queued));
        assert_eq!(running(&queue), (0, 0, 0));
    }

    #[tokio::test]
    async fn an_admission_whose_waiter_left_passes_to_the_next() {
        let queue = AdmissionQueue::new(1);
        let held = queue.admit(None).await;
        let mut gone: Vec<_> = (0..50).map(|_| Box::pin(queue.admit(Some("a")))).collect();
        for wait in &mut gone {
            assert!(futures::poll!(wait).is_pending());
        }
        let mut last = Box::pin(queue.admit(Some("b")));
        assert!(futures::poll!(&mut last).is_pending());
        // The first is admitted but dropped before it is polled again.
        drop(held);
        drop(gone);
        assert!(last.now_or_never().is_some());
        assert_eq!(running(&queue), (0, 0, 0));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn capacity_is_never_exceeded_nor_lost() {
        let queue = AdmissionQueue::new(4);
        let mut tasks = tokio::task::JoinSet::new();
        for index in 0..400_u64 {
            let queue = Arc::clone(&queue);
            tasks.spawn(async move {
                let caller = format!("caller-{}", index % 7);
                let wait = queue.admit(Some(&caller));
                // Some give up while they wait.
                let limit =
                    std::time::Duration::from_millis(if index % 3 == 0 { 2 } else { 5_000 });
                let admitted = tokio::time::timeout(limit, wait).await;
                assert!(running(&queue).0 <= 4);
                if admitted.is_ok() {
                    tokio::time::sleep(std::time::Duration::from_micros(200)).await;
                }
                drop(admitted);
            });
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap();
        }
        assert_eq!(running(&queue), (0, 0, 0));
    }
}
