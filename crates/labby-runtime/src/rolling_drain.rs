//! Runtime-neutral work admission and proof contract.

use std::sync::Arc;

/// Retain through independently running work, including detached cleanup.
pub trait RuntimeDrainLease: Send + Sync {}

/// A source owns its admission and settlement evidence. Mere registration is
/// not evidence that its work is complete.
pub trait RuntimeDrainSource: Send + Sync {
    /// Acquire before admitting work. None means admission is closed.
    fn enter(&self) -> Option<Arc<dyn RuntimeDrainLease>>;

    /// Exact transport boundary: the SDK may register local request work
    /// synchronously before returning a send future. A hosting gate may
    /// preserve an already queued dispatch during reversible drain ONLY
    /// while atomically withdrawing its certainty and retaining ownership.
    /// A committed fence must refuse; other owners retain normal admission.
    fn enter_transport(&self) -> Option<Arc<dyn RuntimeDrainLease>> {
        self.enter()
    }

    /// A verified installation generation predecessor exists. This is a
    /// prerequisite, not source-specific census or settlement proof.
    fn baseline_known(&self) -> bool {
        false
    }

    /// Only after all preexisting work is reconciled and all routes fenced.
    fn mark_accounted(&self) -> bool;

    /// Explicit final receipt after actual owner shutdown under a committed
    /// fence. An ordinary empty queue or dropped owner is not settlement.
    fn mark_shutdown_settled(&self) -> bool {
        false
    }

    /// Withdraw proof when authoritative observation is incomplete.
    fn mark_unknown(&self);
}
