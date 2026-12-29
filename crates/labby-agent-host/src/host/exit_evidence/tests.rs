use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn local_observation_release_does_not_clear_an_unrelated_unknown_exit() {
    struct Count(Arc<AtomicUsize>);
    impl Drop for Count {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let count = Arc::new(AtomicUsize::new(0));
    let lease = || {
        count.fetch_add(1, Ordering::SeqCst);
        UpdateLease::new(Count(count.clone()))
    };
    let owner = ExitUncertainty::default();
    owner.observing(lease()).finish(true);
    assert_eq!(count.load(Ordering::SeqCst), 0);
    owner.observing(lease()).finish(false);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    // Losing the watcher is another incomplete observation, not another
    // historical allocation. A later exact success cannot erase either.
    drop(owner.observing(lease()));
    owner.observing(lease()).finish(true);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    drop(owner);
    assert_eq!(count.load(Ordering::SeqCst), 0);
}
