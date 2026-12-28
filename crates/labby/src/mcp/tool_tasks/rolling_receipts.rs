//! Exact, process-local observation of promoted Code Mode terminal results.
//! The operation's return alone is not rmcp's terminal publication, and an
//! absent/expired task handle is not proof that its underlying work settled.

use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use labby_codemode::CodeModeReceiptOwner;
use rmcp::model::TaskStatus;
use tokio_util::sync::CancellationToken;

use super::lock;

// Bound additional retained task observation independently of the SDK's
// result retention. Saturation withdraws proof, not product task behavior.
const MAX_PENDING_RECEIPTS: usize = 1024;

#[derive(Default)]
pub(super) struct PromotedReceipts {
    pending: Arc<Mutex<HashMap<String, Pending>>>,
}

struct Pending {
    receipt: CodeModeReceiptOwner,
    operation_ok: Arc<AtomicBool>,
    observed: CancellationToken,
}

impl PromotedReceipts {
    pub(super) fn retain(
        &self,
        task_id: String,
        receipt: CodeModeReceiptOwner,
        operation_ok: Arc<AtomicBool>,
        retention: Duration,
    ) {
        let observed = CancellationToken::new();
        {
            let mut pending = lock(&self.pending);
            if pending.len() >= MAX_PENDING_RECEIPTS || pending.contains_key(&task_id) {
                receipt.finish(false);
                return;
            }
            pending.insert(
                task_id.clone(),
                Pending {
                    receipt,
                    operation_ok,
                    observed: observed.clone(),
                },
            );
        }
        let pending = Arc::clone(&self.pending);
        // Do not poll TaskManager: its get_task invokes a global TTL sweep.
        // Preserve existing request-driven expiry and cancellation semantics.
        tokio::spawn(async move {
            tokio::select! {
                () = observed.cancelled() => {}
                () = tokio::time::sleep(retention) => {
                    if let Some(pending) = lock(&pending).remove(&task_id) {
                        pending.receipt.finish(false);
                    }
                }
            }
        });
    }

    /// Called only on the existing authorized tasks/get path after exact
    /// rmcp lookup; non-terminal observations leave the local owner retained.
    pub(super) fn observe(&self, task_id: &str, status: TaskStatus) {
        if matches!(status, TaskStatus::Working | TaskStatus::InputRequired) {
            return;
        }
        if let Some(pending) = lock(&self.pending).remove(task_id) {
            pending.observed.cancel();
            // Only a successful operation witness together with actual SDK
            // Completed publication is a local result observation. Error,
            // cancellation, TTL abort and panic leave settlement unknown.
            pending.receipt.finish(
                status == TaskStatus::Completed && pending.operation_ok.load(Ordering::Acquire),
            );
        }
    }

    /// An authorized request to cancel withdrew exact local success proof
    /// before dispatching the existing cooperative cancellation operation.
    pub(super) fn cancel_requested(&self, task_id: &str) {
        if let Some(pending) = lock(&self.pending).remove(task_id) {
            pending.observed.cancel();
            pending.receipt.finish(false);
        }
    }
}

#[cfg(test)]
#[path = "rolling_receipts_tests.rs"]
mod tests;
