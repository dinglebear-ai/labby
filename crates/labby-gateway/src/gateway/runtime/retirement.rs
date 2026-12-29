//! Local ownership for old pool retirement. Completing the local drain is
//! not evidence of remote operation completion or global quiescence.

use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};
use tokio_util::task::TaskTracker;

/// Sticky observation across pool generations; a cancelled local owner cannot
/// later be turned into a positive closure by observing an empty tracker.
pub(super) struct LocalClosure {
    all_clean: Arc<AtomicBool>,
    complete: bool,
}

impl LocalClosure {
    pub(super) fn new(all_clean: Arc<AtomicBool>) -> Self {
        Self {
            all_clean,
            complete: false,
        }
    }

    pub(super) fn complete(&mut self) {
        self.complete = true;
    }
}

impl Drop for LocalClosure {
    fn drop(&mut self) {
        if !self.complete {
            self.all_clean.store(false, Ordering::Release);
        }
    }
}

pub(crate) struct RetirementAdmission {
    source: Option<Arc<dyn RuntimeDrainSource>>,
    _lease: Option<Arc<dyn RuntimeDrainLease>>,
    running: bool,
}

impl RetirementAdmission {
    pub(crate) fn new(source: Option<Arc<dyn RuntimeDrainSource>>) -> Result<Self, String> {
        let lease = source
            .as_ref()
            .map(|source| {
                source
                    .enter()
                    .ok_or_else(|| "upstream admission is closed for a rolling update".to_string())
            })
            .transpose()?;
        Ok(Self {
            source,
            _lease: lease,
            running: false,
        })
    }

    pub(super) fn spawn(
        mut self,
        tracker: &TaskTracker,
        drain: impl Future<Output = ()> + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        // Set before spawn: even cancellation before the initial poll must
        // withdraw the source proof, without claiming remote settlement.
        self.running = true;
        tracker.spawn(async move {
            drain.await;
            self.running = false;
            drop(self);
        })
    }
}

impl Drop for RetirementAdmission {
    fn drop(&mut self) {
        if self.running
            && let Some(source) = &self.source
        {
            source.mark_unknown();
        }
    }
}

#[cfg(test)]
#[path = "retirement_tests.rs"]
mod tests;
