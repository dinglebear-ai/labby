//! Current-process exit observations, not durable containment or remote receipts.
use std::sync::{Arc, Mutex, PoisonError};

use super::UpdateLease;

/// A best-effort scan observed no members of its existing local scope. This
/// does not establish that an escaped or unobservable process has stopped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ScopeObservation {
    NoMembersObserved,
    Unknown,
}

/// Keep one blocker per owner for an unresolved local exit. This is
/// intentionally independent of ordinary stop/retry/UI semantics.
#[derive(Clone, Default)]
pub(crate) struct ExitUncertainty(Arc<Mutex<Option<UpdateLease>>>);

impl ExitUncertainty {
    pub(crate) fn retain(&self, lease: UpdateLease) {
        let mut unknown = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if unknown.is_none() {
            *unknown = Some(lease);
        }
    }

    pub(crate) fn observing(&self, lease: UpdateLease) -> ExitObservation {
        ExitObservation {
            owner: self.clone(),
            lease: Some(lease),
        }
    }
}

pub(crate) struct ExitObservation {
    owner: ExitUncertainty,
    lease: Option<UpdateLease>,
}

impl ExitObservation {
    /// Release only the current observation's lease. Earlier uncertainty is
    /// sticky; an unrelated later success is not its terminal receipt.
    pub(crate) fn finish(mut self, observed: bool) {
        if observed {
            drop(self.lease.take());
        }
    }
}

impl Drop for ExitObservation {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.owner.retain(lease);
        }
    }
}

#[cfg(test)]
mod tests;
