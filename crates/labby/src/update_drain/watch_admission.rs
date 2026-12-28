//! Idle file watchers are not active work. A settled burst holds its
//! pending wake until admission reopens, then runs under a lease.

use std::{sync::Arc, time::Duration};

use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};

pub(crate) async fn wait_for_admission(
    source: Option<&Arc<dyn RuntimeDrainSource>>,
) -> Option<Arc<dyn RuntimeDrainLease>> {
    let source = source?;
    loop {
        if let Some(lease) = source.enter() {
            return Some(lease);
        }
        // Gate expiry and cancellation are evaluated by enter itself. Keep the
        // pending burst local and do not touch files, models or peers here.
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[cfg(test)]
#[path = "watch_admission_tests.rs"]
mod tests;
