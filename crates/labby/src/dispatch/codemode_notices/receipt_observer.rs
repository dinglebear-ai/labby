//! Process-local observation of durable delivery receipts. This cannot
//! qualify the whole source: stdio and bridge processes may independently
//! open the same inbox, beyond this store's admission and connection lock.

use std::sync::{Arc, Mutex};

use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};
use rusqlite::Connection;

use super::NoticeError;

#[derive(Clone, Default)]
pub(super) struct ReceiptObserver(Arc<Mutex<Option<Arc<dyn RuntimeDrainSource>>>>);

impl ReceiptObserver {
    pub(super) fn bind(&self, source: Arc<dyn RuntimeDrainSource>) {
        let mut current = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(previous) = current.as_ref()
            && !Arc::ptr_eq(previous, &source)
        {
            previous.mark_unknown();
            source.mark_unknown();
        }
        *current = Some(source);
    }

    pub(super) fn source(&self) -> Option<Arc<dyn RuntimeDrainSource>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

pub(super) struct Evidence {
    pub(super) unknown: bool,
    pub(super) open: bool,
}

pub(super) fn read(db: &Connection) -> Result<Evidence, NoticeError> {
    Ok(db.query_row(
        "SELECT legacy_unknown OR escaped_unknown,
                EXISTS(SELECT 1 FROM agent_event_attempt_receipts)
         FROM agent_event_delivery_proof WHERE id=1",
        [],
        |row| {
            Ok(Evidence {
                unknown: row.get(0)?,
                open: row.get(1)?,
            })
        },
    )?)
}

/// Own SQLite work through the actual closure exit, including a caller
/// deadline. If there is no new admission, withdraw proof before allowing
/// existing ordinary store behavior to continue.
pub(super) struct ReceiptWork {
    source: Option<Arc<dyn RuntimeDrainSource>>,
    _lease: Option<Arc<dyn RuntimeDrainLease>>,
    observed: bool,
}

impl ReceiptWork {
    pub(super) fn begin(
        source: Option<Arc<dyn RuntimeDrainSource>>,
        mut lease: Option<Arc<dyn RuntimeDrainLease>>,
    ) -> Self {
        if lease.is_none()
            && let Some(source) = &source
        {
            lease = source.enter();
            if lease.is_none() {
                source.mark_unknown();
            }
        }
        Self {
            source,
            _lease: lease,
            observed: false,
        }
    }

    pub(super) fn observe(&mut self, db: &Connection, work_ok: bool) {
        if let Some(source) = &self.source
            && (!work_ok || !matches!(read(db), Ok(evidence) if !evidence.unknown))
        {
            source.mark_unknown();
        }
        self.observed = true;
    }
}

impl Drop for ReceiptWork {
    fn drop(&mut self) {
        if !self.observed
            && let Some(source) = &self.source
        {
            // Before releasing the lease, including panic or failed lock.
            source.mark_unknown();
        }
    }
}

#[cfg(test)]
#[path = "receipt_observer_tests.rs"]
mod tests;
