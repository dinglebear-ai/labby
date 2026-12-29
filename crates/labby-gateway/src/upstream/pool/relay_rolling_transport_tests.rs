use super::*;
use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Default)]
struct Source {
    open: AtomicBool,
    active: Arc<AtomicUsize>,
    unknown: AtomicBool,
}
struct Lease(Arc<AtomicUsize>);
impl RuntimeDrainLease for Lease {}
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
impl RuntimeDrainSource for Source {
    fn enter(&self) -> Option<Arc<dyn RuntimeDrainLease>> {
        panic!("private transport uses the transport admission gate")
    }
    fn enter_transport(&self) -> Option<Arc<dyn RuntimeDrainLease>> {
        if !self.open.load(Ordering::SeqCst) {
            return None;
        }
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(self.active.clone())))
    }
    fn mark_accounted(&self) -> bool {
        panic!("private relay transport cannot prove source settlement")
    }
    fn mark_unknown(&self) {
        assert_eq!(self.active.load(Ordering::SeqCst), 1);
        self.unknown.store(true, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn private_relay_warm_handout_requires_transport_admission_and_withdraws() {
    use super::super::relay_input_testkit::{SESSION, modern_fixture};
    let fixture = modern_fixture(Duration::from_secs(5)).await;
    let source = Arc::new(Source::default());
    let pool = fixture.pool.with_rolling_source(Some(source.clone()));
    let key = (
        fixture.config.name.clone(),
        SESSION,
        None,
        capability_fingerprint(&fixture.capabilities),
    );
    let denied = pool
        .acquire_relay_for_key(
            &fixture.config,
            None,
            fixture.downstream.peer().clone(),
            fixture.capabilities.clone(),
            key.clone(),
        )
        .await;
    assert!(matches!(
        denied,
        Err(Some(super::super::CapabilityCallError::Other { .. }))
    ));
    assert!(!source.unknown.load(Ordering::SeqCst));
    assert!(pool.relay_connections.read().await.contains_key(&key));

    source.open.store(true, Ordering::SeqCst);
    let accepted = pool
        .acquire_relay_for_key(
            &fixture.config,
            None,
            fixture.downstream.peer().clone(),
            fixture.capabilities.clone(),
            key,
        )
        .await;
    assert!(accepted.is_ok());
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
}

#[test]
fn private_relay_transport_lease_spans_actual_owner_scope() {
    let source = Arc::new(Source::default());
    source.open.store(true, Ordering::SeqCst);
    let pool = UpstreamPool::new().with_rolling_source(Some(source.clone()));
    let lease = pool.enter_private_relay_transport().unwrap();
    assert!(source.unknown.load(Ordering::SeqCst));
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    drop(lease);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
}
