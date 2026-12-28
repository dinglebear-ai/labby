//! Conservative evidence for rolling settlement, separate from run UI state.
use std::sync::{Arc, Mutex, PoisonError};

use ahp_types::state::AutomationRunLifecycle;

use super::{HOST_RESTARTED, WEBHOOK};
use crate::host::{UpdateLease, automations::RunRecord};

/// One retained lease is enough to refuse a handoff with unresolved outcomes.
/// This is intentionally not an unbounded ledger of past run allocations.
#[derive(Default, Clone)]
pub(super) struct Uncertainty(Arc<Mutex<Option<UpdateLease>>>);

impl Uncertainty {
    pub(super) fn retain(&self, lease: UpdateLease) {
        let mut unknown = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if unknown.is_none() {
            *unknown = Some(lease);
        }
    }

    pub(super) fn protect(&self, lease: UpdateLease) -> PendingOutcome {
        PendingOutcome {
            uncertainty: self.clone(),
            lease: Some(lease),
        }
    }
}

/// An asynchronous claim or callback may have crossed an effect boundary even
/// if its caller stopped waiting (SQLite work and remote tools can outlive
/// the local future). Confirmation transfers the token; otherwise Drop
/// retains one unknown-outcome blocker. It does not replay anything.
pub(super) struct PendingOutcome {
    uncertainty: Uncertainty,
    lease: Option<UpdateLease>,
}

impl PendingOutcome {
    pub(super) fn confirmed(mut self) -> UpdateLease {
        self.lease.take().expect("pending outcome owns its lease")
    }
}

impl Drop for PendingOutcome {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.uncertainty.retain(lease);
        }
    }
}

/// Inspect original durable evidence, before ordinary restart recovery marks a
/// locally interrupted run failed (or queues its existing event again). Neither
/// that rewrite nor a historical webhook run proves old external work ended.
pub(super) fn prior_outcome_unknown(run: &RunRecord) -> bool {
    match &run.state.lifecycle {
        AutomationRunLifecycle::Running(_) => return true,
        AutomationRunLifecycle::Pending(_)
            if !run.state.sessions.is_empty() || run.state.primary_session.is_some() =>
        {
            return true;
        }
        AutomationRunLifecycle::Failed(failed) if failed.error.error_type == HOST_RESTARTED => {
            return true;
        }
        _ => {}
    }
    // Outbound webhook received/answered calls have no durable completion
    // receipt. Historical terminal run state does not settle their outcomes.
    run.trigger()
        .and_then(|origin| origin.event.as_ref())
        .and_then(|event| event.get("type"))
        .and_then(serde_json::Value::as_str)
        == Some(WEBHOOK)
}

#[cfg(test)]
mod tests;
