use std::sync::{Arc, OnceLock, RwLock};

use labby_runtime::error::ToolError;

use super::manager::GatewayManager;

fn manager_slot() -> &'static RwLock<Option<Arc<GatewayManager>>> {
    static GATEWAY_MANAGER: OnceLock<RwLock<Option<Arc<GatewayManager>>>> = OnceLock::new();
    GATEWAY_MANAGER.get_or_init(|| RwLock::new(None))
}

pub fn install_gateway_manager(manager: Arc<GatewayManager>) {
    *manager_slot()
        .write()
        .expect("gateway manager lock poisoned") = Some(manager);
}

/// Retire an exact, privately completed local CLI manager, closing its owned
/// resources before reporting success. The caller must already have proved
/// the operation launched no detached/unsettled work. This only proves the
/// global handle and caller were the last strong owners, not pool settlement.
pub fn retire_exclusive_local_gateway_manager(manager: Arc<GatewayManager>) -> bool {
    retire_exact(manager_slot(), manager)
}

fn retire_exact<T>(slot: &RwLock<Option<Arc<T>>>, manager: Arc<T>) -> bool {
    let Ok(mut installed) = slot.write() else {
        return false;
    };
    if !installed
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &manager))
        || Arc::strong_count(&manager) != 2
    {
        return false;
    }
    drop(installed.take());
    match Arc::try_unwrap(manager) {
        Ok(owner) => {
            // No future global lookup can acquire this owner, and an actual
            // owned drop now closes its resources. Avoid holding the slot
            // lock during destruction.
            drop(installed);
            drop(owner);
            true
        }
        Err(manager) => {
            // A concurrent strong owner appeared (e.g. weak upgrade). Restore
            // exactly the same published manager; no terminal receipt.
            *installed = Some(manager);
            false
        }
    }
}

pub fn current_gateway_manager() -> Option<Arc<GatewayManager>> {
    manager_slot()
        .read()
        .expect("gateway manager lock poisoned")
        .clone()
}

pub fn require_gateway_manager() -> Result<Arc<GatewayManager>, ToolError> {
    current_gateway_manager().ok_or_else(not_configured_error)
}

pub(crate) fn not_configured_error() -> ToolError {
    ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: "gateway manager not wired".to_string(),
    }
}

/// Atomically replace the installed gateway manager and return the previous
/// value.  Intended for unit tests that need to exercise the managerless path.
#[cfg(test)]
pub(crate) fn swap_gateway_manager_for_test(
    new: Option<Arc<GatewayManager>>,
) -> Option<Arc<GatewayManager>> {
    let mut guard = manager_slot()
        .write()
        .expect("gateway manager lock poisoned");
    std::mem::replace(&mut *guard, new)
}

#[cfg(test)]
#[path = "client_local_retirement_tests.rs"]
mod local_retirement_tests;
