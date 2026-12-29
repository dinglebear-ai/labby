//! Local receipt ownership is distinct from runner and remote task settlement.

use std::sync::Arc;

use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};

/// Retains the run's local terminal-record owner beyond runner completion.
/// This is observation of local work, not durable task or upstream proof.
pub struct CodeModeReceiptOwner {
    source: Option<Arc<dyn RuntimeDrainSource>>,
    _lease: Option<Arc<dyn RuntimeDrainLease>>,
    observed: bool,
}

impl CodeModeReceiptOwner {
    pub(super) fn begin(source: Option<Arc<dyn RuntimeDrainSource>>) -> Self {
        let lease = source.as_ref().and_then(|source| source.enter());
        if lease.is_none()
            && let Some(source) = &source
        {
            // Receipt persistence is fail-open. An already admitted run may
            // still need to persist its result during drain; withdraw proof
            // rather than changing that behavior or losing its result.
            source.mark_unknown();
        }
        Self {
            source,
            _lease: lease,
            observed: false,
        }
    }

    /// Record whether the actual local completion was observed. A failure or
    /// an unknown result cannot qualify the enclosing source.
    pub fn finish(mut self, observed: bool) {
        if !observed && let Some(source) = &self.source {
            source.mark_unknown();
        }
        self.observed = true;
    }
}

impl Drop for CodeModeReceiptOwner {
    fn drop(&mut self) {
        if !self.observed
            && let Some(source) = &self.source
        {
            // Cancellation can leave a blocking SQLite worker running.
            // Withdraw proof before _lease is released; do not infer commit
            // or rollback from the disappearance of its async waiter.
            source.mark_unknown();
        }
    }
}

#[cfg(test)]
#[path = "receipt_owner_tests.rs"]
mod tests;
