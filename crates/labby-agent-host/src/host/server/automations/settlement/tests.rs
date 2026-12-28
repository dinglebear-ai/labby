use super::*;
use crate::host::server::automations::{ended, error_info, new_run};
use crate::host::state::RunEnd;
use crate::{OwnerId, store::SqliteSessionStore};
use ahp_types::state::{
    AutomationManualRunOrigin, AutomationRunOrigin, AutomationRunningRunLifecycle,
    AutomationTriggeredRunOrigin,
};
use jiff::Timestamp;
use std::sync::atomic::{AtomicUsize, Ordering};

fn manual() -> RunRecord {
    new_run(
        OwnerId::new("fixture"),
        "ahp-automation:/fixture".into(),
        AutomationRunOrigin::Manual(AutomationManualRunOrigin {}),
        Some("fixture-request".into()),
        Timestamp::now(),
    )
}

#[test]
fn persisted_restart_and_webhook_outcomes_are_not_terminal_process_evidence() {
    let mut run = manual();
    assert!(!prior_outcome_unknown(&run));
    let safe_cancelled = ended(&run, RunEnd::Cancelled).unwrap();
    assert!(!prior_outcome_unknown(&safe_cancelled));
    run.state.sessions.push("ahp-session:/fixture".into());
    assert!(prior_outcome_unknown(&run));
    run.state.lifecycle = AutomationRunLifecycle::Running(AutomationRunningRunLifecycle {
        created_at: Timestamp::now().to_string(),
        started_at: Timestamp::now().to_string(),
    });
    assert!(prior_outcome_unknown(&run));
    let restarted = ended(&run, RunEnd::Failed(error_info(HOST_RESTARTED, "restart"))).unwrap();
    assert!(prior_outcome_unknown(&restarted));
    // Existing restart policy may requeue the event; it must not erase the
    // owner's original running outcome evidence.
    assert!(run.wait_again());
    assert!(!prior_outcome_unknown(&run));
    run.state.origin = AutomationRunOrigin::Trigger(AutomationTriggeredRunOrigin {
        trigger_id: "fixture-trigger".into(),
        scheduled_for: None,
        catch_up: None,
        event: serde_json::json!({"type": WEBHOOK, "id": "fixture-event"})
            .as_object()
            .cloned(),
    });
    assert!(prior_outcome_unknown(
        &ended(&run, RunEnd::Cancelled).unwrap()
    ));
}

#[test]
fn abandoned_outcome_retains_one_blocker_but_confirmed_outcome_transfers_lease() {
    struct DropCount(Arc<AtomicUsize>);
    impl Drop for DropCount {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let count = Arc::new(AtomicUsize::new(0));
    let make = || {
        count.fetch_add(1, Ordering::SeqCst);
        UpdateLease::new(DropCount(count.clone()))
    };
    let unknown = Uncertainty::default();
    let confirmed = unknown.protect(make()).confirmed();
    drop(confirmed);
    assert_eq!(count.load(Ordering::SeqCst), 0);
    drop(unknown.protect(make()));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    // Further ambiguous claims/callbacks keep one blocker, not a growing
    // history of retained allocations.
    drop(unknown.protect(make()));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    drop(unknown);
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn missing_run_row_is_not_a_terminal_persistence_receipt() {
    let store = SqliteSessionStore::memory().unwrap();
    let run = manual();
    store.claim_run(&run, None).await.unwrap();
    let ended = ended(&run, RunEnd::Cancelled).unwrap();
    assert!(store.put_run_observed(&ended).await.unwrap());
    store
        .delete_automation(&run.owner, &run.state.automation)
        .await
        .unwrap();
    // Normal update still tolerates a missing row; rolling proof does not.
    store.put_run(&ended).await.unwrap();
    assert!(!store.put_run_observed(&ended).await.unwrap());
}
