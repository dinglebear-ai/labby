//! Runtime-neutral work admission and proof contract.

use std::sync::Arc;

/// Retain through independently running work, including detached cleanup.
pub trait RuntimeDrainLease: Send + Sync {}

/// A source owns its admission and settlement evidence. Mere registration is
/// not evidence that its work is complete.
pub trait RuntimeDrainSource: Send + Sync {
    /// Acquire before admitting work. None means admission is closed.
    fn enter(&self) -> Option<Arc<dyn RuntimeDrainLease>>;

    /// Only after all preexisting work is reconciled and all routes fenced.
    fn mark_accounted(&self) -> bool;

    /// Withdraw proof when authoritative observation is incomplete.
    fn mark_unknown(&self);
}
