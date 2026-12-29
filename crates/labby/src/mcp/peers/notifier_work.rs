//! A local event fanout is active work, but waiting for another event is not.
use std::sync::Arc;

use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};

pub(super) struct NotifierWork {
    source: Option<Arc<dyn RuntimeDrainSource>>,
    _lease: Option<Arc<dyn RuntimeDrainLease>>,
    completed: bool,
}

impl NotifierWork {
    pub(super) async fn admit(source: Option<Arc<dyn RuntimeDrainSource>>) -> Self {
        let lease = crate::update_drain::watch_admission::wait_for_admission(source.as_ref()).await;
        Self {
            source,
            _lease: lease,
            completed: false,
        }
    }

    pub(super) fn complete(&mut self) {
        self.completed = true;
    }
}

impl Drop for NotifierWork {
    fn drop(&mut self) {
        if !self.completed
            && let Some(source) = &self.source
        {
            source.mark_unknown();
        }
    }
}

#[cfg(test)]
#[path = "notifier_work_tests.rs"]
mod tests;
