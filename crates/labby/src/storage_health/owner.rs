//! Installation-owned lifetime of the storage watch (including held startup).
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

pub(crate) struct StorageWatchOwner {
    inner: Arc<Inner>,
}

struct Inner {
    closed: AtomicBool,
    unknown: AtomicBool,
    cancel: CancellationToken,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl StorageWatchOwner {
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

    /// The held startup callback captures only worker state, not an owner
    /// whose existence could keep admission open after an early startup error.
    pub(crate) fn launcher(
        &self,
        directories: Vec<PathBuf>,
        health: Arc<SubsystemHealth>,
        source: Option<Arc<dyn RuntimeDrainSource>>,
    ) -> impl FnOnce() + Send + 'static {
        self.launcher_with(move |cancel| watch_owned(directories, health, cancel, source))
    }

    fn launcher_with<F>(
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

    fn close(&self) {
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

impl Drop for StorageWatchOwner {
    fn drop(&mut self) {
        self.close();
        // Drop cannot join an OS operation. An early startup failure still
        // closes held admission and cancels an already-started watch; normal
        // shutdown must explicitly join before claiming settlement.
        if self.inner.task.try_lock().is_ok_and(|task| task.is_some()) {
            tracing::warn!(
                subsystem = "storage",
                "storage watch owner dropped before joining; settlement unknown"
            );
        }
    }
}

#[cfg(test)]
mod tests;
