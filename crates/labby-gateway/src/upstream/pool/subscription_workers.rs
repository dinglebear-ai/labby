//! Generation-local ownership of subscription setup, listeners, reconnects,
//! legacy teardown, and queued reconciliation. Closing a TaskTracker alone
//! does not stop new tokens being created: serialize admission and permanent
//! closure so the final wait cannot race a newly detached worker.

use std::sync::{Arc, Mutex};

use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};

#[derive(Clone, Default)]
pub(super) struct SubscriptionWorkers {
    closed: Arc<Mutex<bool>>,
    tracker: TaskTracker,
}

impl SubscriptionWorkers {
    /// A token counts work before its first await and can move into the
    /// detached continuation. Dropping an unstarted future releases its token.
    pub(super) fn admit(&self) -> Option<TaskTrackerToken> {
        let closed = self
            .closed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *closed {
            None
        } else {
            Some(self.tracker.token())
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        *self
            .closed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Permanent for this pool generation; a new pool has a fresh tracker.
    pub(super) fn close(&self) {
        let mut closed = self
            .closed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *closed = true;
        self.tracker.close();
    }

    /// Wait only for owned local futures. In particular, this is not proof
    /// that a cancelled or timed-out operation completed at a remote peer.
    pub(super) async fn wait(&self) {
        self.tracker.wait().await;
    }
}

#[cfg(test)]
#[path = "subscription_workers_tests.rs"]
mod tests;
