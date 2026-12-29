//! Ownership of locally spawned relay futures. Completion of this tracker
//! does not establish remote execution, tunnel, or loan settlement.

use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio_util::{sync::CancellationToken, task::TaskTracker};

#[derive(Debug, Default)]
pub(super) struct LocalTasks {
    admission: Mutex<()>,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl LocalTasks {
    /// A synchronous owner operation may register workers and publish their
    /// owning state before close can drain it. Never hold across an await.
    pub(super) fn admit(&self) -> Option<LocalAdmission<'_>> {
        let lock = self
            .admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.tasks.is_closed() {
            return None;
        }
        Some(LocalAdmission {
            owner: self,
            _lock: lock,
        })
    }

    /// Register before a local future can start. Closing and task admission
    /// share one lock, so wait cannot miss a late registration.
    pub(super) fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) -> bool {
        let Some(admission) = self.admit() else {
            return false;
        };
        admission.spawn(future);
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

/// Proof that the local owner cannot close admission while its synchronous
/// publication/registration is in progress.
pub(super) struct LocalAdmission<'a> {
    owner: &'a LocalTasks,
    _lock: MutexGuard<'a, ()>,
}

impl LocalAdmission<'_> {
    pub(super) fn spawn<F>(&self, future: F)
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        drop(
            self.owner
                .tasks
                .spawn(self.owner.stop.clone().run_until_cancelled_owned(future)),
        );
    }
}

impl Drop for LocalTasks {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests;
