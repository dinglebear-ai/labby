//! Ownership of locally spawned relay futures. Completion of this tracker
//! does not establish remote execution, tunnel, or loan settlement.

use std::future::Future;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio_util::{sync::CancellationToken, task::TaskTracker};

#[derive(Debug, Default)]
pub(super) struct LocalTasks {
    admission: Mutex<()>,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl LocalTasks {
    /// Register before a local future can start. Closing and task admission
    /// share one lock, so wait cannot miss a late registration.
    pub(super) fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) -> bool {
        let _admission = self
            .admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.tasks.is_closed() {
            return false;
        }
        drop(
            self.tasks
                .spawn(self.stop.clone().run_until_cancelled_owned(future)),
        );
        true
    }

    pub(super) fn close(&self) {
        let _admission = self
            .admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.tasks.close();
        self.stop.cancel();
    }

    /// Wait for admitted local futures to actually return or be cancelled.
    /// A deadline is unknown completion, not a successful join.
    pub(super) async fn close_and_wait(&self, budget: Duration) -> bool {
        self.close();
        tokio::time::timeout(budget, self.tasks.wait())
            .await
            .is_ok()
    }
}

impl Drop for LocalTasks {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests;
