use super::*;

#[test]
fn delivery_worker_refuses_duplicate_source_registration_and_reports_degraded() {
    let gate = crate::update_drain::DrainGate::unsupported();
    let health = crate::runtime_health::SubsystemHealth::default();
    let first = event_delivery_admission(&gate, &health).unwrap();
    assert!(health.degraded_codes().is_empty());
    assert!(event_delivery_admission(&gate, &health).is_none());
    assert!(
        health
            .degraded_codes()
            .contains(&crate::runtime_health::AGENT_EVENTS_DELIVERY_UNAVAILABLE)
    );
    assert!(first.enter().is_some());
}
