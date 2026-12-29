//! The local Stash census remains authoritative even during candidate startup
//! when the installation's ordinary admission gate is closed.
use std::sync::{Arc, Mutex};

use labby_runtime::RuntimeDrainLease;
use tokio::sync::Notify;

#[derive(Default)]
pub(super) struct StashWorkOwner {
    state: Mutex<State>,
    changed: Notify,
}

#[derive(Default)]
struct State {
    closed: bool,
    active: usize,
}

struct WorkLease {
    owner: Arc<StashWorkOwner>,
    _source: Option<Arc<dyn RuntimeDrainLease>>,
}
impl RuntimeDrainLease for WorkLease {}
impl Drop for WorkLease {
    fn drop(&mut self) {
        let mut state = self
            .owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.active -= 1;
        if state.active == 0 {
            self.owner.changed.notify_one();
        }
    }
}

impl StashWorkOwner {
    pub(super) fn enter(
        self: &Arc<Self>,
        source: Option<Arc<dyn RuntimeDrainLease>>,
    ) -> Option<Arc<dyn RuntimeDrainLease>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return None;
        }
        state.active += 1;
        Some(Arc::new(WorkLease {
            owner: self.clone(),
            _source: source,
        }))
    }

    pub(super) fn close(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .closed = true;
    }

    /// A single shutdown owner waits after admission has been closed.
    pub(super) async fn wait_idle(&self) {
        loop {
            if self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active
                == 0
            {
                return;
            }
            self.changed.notified().await;
        }
    }
}
