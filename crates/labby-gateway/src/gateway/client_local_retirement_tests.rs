use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct DropProbe(Arc<AtomicUsize>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn exact_last_owner_is_destroyed_before_returning_terminal() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let owner = Arc::new(DropProbe(Arc::clone(&dropped)));
    let slot = RwLock::new(Some(Arc::clone(&owner)));
    assert!(retire_exact(&slot, owner));
    assert!(slot.read().unwrap().is_none());
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}

#[test]
fn surviving_or_wrong_owner_refuses_and_preserves_published_slot() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let owner = Arc::new(DropProbe(Arc::clone(&dropped)));
    let slot = RwLock::new(Some(Arc::clone(&owner)));
    let survivor = Arc::clone(&owner);
    assert!(!retire_exact(&slot, owner));
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    assert!(Arc::ptr_eq(
        slot.read().unwrap().as_ref().unwrap(),
        &survivor
    ));

    let other_dropped = Arc::new(AtomicUsize::new(0));
    assert!(!retire_exact(
        &slot,
        Arc::new(DropProbe(Arc::clone(&other_dropped)))
    ));
    assert!(Arc::ptr_eq(
        slot.read().unwrap().as_ref().unwrap(),
        &survivor
    ));
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    assert_eq!(other_dropped.load(Ordering::SeqCst), 1);
}
