//! Installation-owned lifetime of a cooperatively stopped background worker.
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};

use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

// Shared hosted owner for actual product work that has not yet acquired a
// complete local settlement contract. Ordinary routes continue unchanged.
static HOSTED_BACKGROUND: std::sync::OnceLock<Arc<dyn labby_runtime::RuntimeDrainSource>> =
    std::sync::OnceLock::new();

pub(crate) fn bind_hosted_source(source: Arc<dyn labby_runtime::RuntimeDrainSource>) {
    if let Err(source) = HOSTED_BACKGROUND.set(source) {
        source.mark_unknown();
        if let Some(existing) = HOSTED_BACKGROUND.get() {
            existing.mark_unknown();
        }
    }
}

pub(crate) fn withdraw_for_actual_unowned_work() {
    if let Some(source) = HOSTED_BACKGROUND.get() {
        source.mark_unknown();
    }
}

pub(crate) struct OwnedBackgroundWorker {
    inner: Arc<Inner>,
}

struct Inner {
    closed: AtomicBool,
    unknown: AtomicBool,
    cancel: CancellationToken,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl OwnedBackgroundWorker {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                closed: AtomicBool::new(false),
                unknown: AtomicBool::new(false),
                cancel: CancellationToken::new(),
                task: tokio::sync::Mutex::new(None),
            }),
        }
    }

    /// Held callbacks own the state but cannot start after the owner closes.
    pub(crate) fn launcher_with<F>(
        &self,
        worker: impl FnOnce(CancellationToken) -> F + Send + 'static,
    ) -> impl FnOnce() + Send + 'static
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        move || {
            // The callback is synchronous. Contention is possible only with
            // another launch or shutdown; neither requires a duplicate task.
            let Ok(mut task) = inner.task.try_lock() else {
                return;
            };
            if inner.closed.load(Ordering::Acquire) || task.is_some() {
                return;
            }
            let cancel = inner.cancel.clone();
            *task = Some(tokio::spawn(async move {
                // Closing can race an already admitted launcher. Don't even
                // construct the worker if cancellation arrived before polling.
                if !cancel.is_cancelled() {
                    worker(cancel).await;
                }
            }));
        }
    }

    pub(crate) fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        self.inner.cancel.cancel();
    }

    /// Stop future admission and observe actual worker settlement by a deadline.
    /// False is unknown, never permission to abort or claim it finished. The
    /// JoinHandle remains owned after a timed-out or cancelled observation.
    pub(crate) async fn shutdown(&self, timeout: Duration) -> bool {
        self.close();
        let deadline = tokio::time::Instant::now() + timeout;
        let Ok(mut task) = tokio::time::timeout_at(deadline, self.inner.task.lock()).await else {
            return false;
        };
        let Some(worker) = task.as_mut() else {
            return !self.inner.unknown.load(Ordering::Acquire);
        };
        match tokio::time::timeout_at(deadline, worker).await {
            Ok(result) => {
                drop(task.take());
                if result.is_err() {
                    self.inner.unknown.store(true, Ordering::Release);
                }
                result.is_ok()
            }
            Err(_) => false,
        }
    }
}

impl Drop for OwnedBackgroundWorker {
    fn drop(&mut self) {
        self.close();
        // Drop cannot join an OS operation. An early startup failure still
        // closes held admission and cancels an already-started watch; normal
        // shutdown must explicitly join before claiming settlement.
        if self.inner.task.try_lock().is_ok_and(|task| task.is_some()) {
            tracing::warn!(
                subsystem = "startup",
                "background worker owner dropped before joining; settlement unknown"
            );
        }
    }
}

/// Actual hosted worker ownership, with one bounded shutdown deadline for
/// the whole selected inventory. Close all admission before waiting for any.
#[derive(Default)]
pub(crate) struct OwnedBackgroundWorkers {
    workers: Vec<OwnedBackgroundWorker>,
}

impl OwnedBackgroundWorkers {
    pub(crate) fn launch<F>(
        &mut self,
        startup: &mut super::startup_effects::StartupEffects,
        worker: impl FnOnce(CancellationToken) -> F + Send + 'static,
    ) where
        F: Future<Output = ()> + Send + 'static,
    {
        let owner = OwnedBackgroundWorker::new();
        startup.start_or_hold(owner.launcher_with(worker));
        self.workers.push(owner);
    }

    pub(crate) async fn shutdown(&self, timeout: Duration) -> bool {
        for owner in &self.workers {
            owner.close();
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let mut settled = true;
        for owner in &self.workers {
            settled &= owner
                .shutdown(deadline.saturating_duration_since(tokio::time::Instant::now()))
                .await;
        }
        settled
    }
}

#[cfg(test)]
mod tests;
