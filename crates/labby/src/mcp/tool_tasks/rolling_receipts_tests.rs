use super::*;
use labby_codemode::{RunnerPool, RunnerSpawn};
use labby_runtime::{RuntimeDrainLease, RuntimeDrainSource};
use rmcp::model::CallToolResult;
use rmcp::task_manager::{TaskManager, TaskOptions};
use std::sync::atomic::AtomicUsize;

#[derive(Default)]
struct Source {
    active: Arc<AtomicUsize>,
    unknown: AtomicBool,
    uncertain_with_owner: AtomicBool,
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
        self.active.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(Lease(Arc::clone(&self.active))))
    }
    fn mark_accounted(&self) -> bool {
        panic!("promoted result is not whole-source proof")
    }
    fn mark_unknown(&self) {
        self.unknown.store(true, Ordering::SeqCst);
        if self.active.load(Ordering::SeqCst) > 0 {
            self.uncertain_with_owner.store(true, Ordering::SeqCst);
        }
    }
}

fn receipt() -> (Arc<Source>, CodeModeReceiptOwner) {
    let source = Arc::new(Source::default());
    let mut pool = RunnerPool::with_spawn(RunnerSpawn {
        program: "unused".into(),
        args: Vec::new(),
    });
    pool.set_rolling_source(source.clone());
    (source, pool.begin_receipt_owner())
}

#[tokio::test]
async fn exact_actual_sdk_terminal_and_operation_witness_are_both_required() {
    let (source, receipt) = receipt();
    let observation = PromotedReceipts::default();
    let operation_ok = Arc::new(AtomicBool::new(false));
    let witness = Arc::clone(&operation_ok);
    let manager = TaskManager::new();
    let (finish, wait) = tokio::sync::oneshot::channel::<()>();
    let task = manager.spawn(TaskOptions::new().with_ttl_ms(60_000), move |_| {
        Box::pin(async move {
            wait.await.unwrap();
            witness.store(true, Ordering::Release);
            Ok(CallToolResult::structured(
                serde_json::json!({"fixture":true}),
            ))
        })
    });
    observation.retain(
        task.task_id.clone(),
        receipt,
        operation_ok,
        Duration::from_secs(120),
    );
    observation.observe(
        &task.task_id,
        manager.get_task(&task.task_id).unwrap().task.status(),
    );
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    finish.send(()).unwrap();
    let terminal = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = manager.get_task(&task.task_id).unwrap().task.status();
            if status == TaskStatus::Completed {
                break status;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // A completed operation and a different task's status cannot consume
    // the receipt; only this task's existing authorized lookup does.
    observation.observe("other-task", terminal);
    assert_eq!(source.active.load(Ordering::SeqCst), 1);
    assert!(!source.unknown.load(Ordering::SeqCst));
    observation.observe(&task.task_id, terminal);
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(!source.unknown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn missing_witness_or_cancelled_observation_withdraws_before_release() {
    for cancel in [false, true] {
        let (source, receipt) = receipt();
        let observation = PromotedReceipts::default();
        observation.retain(
            "same-task".into(),
            receipt,
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(120),
        );
        if cancel {
            observation.cancel_requested("same-task");
        } else {
            observation.observe("same-task", TaskStatus::Completed);
        }
        assert!(source.unknown.load(Ordering::SeqCst));
        assert!(source.uncertain_with_owner.load(Ordering::SeqCst));
        assert_eq!(source.active.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn unobserved_terminal_retention_expires_without_polling_or_claiming_success() {
    let (source, receipt) = receipt();
    let observation = PromotedReceipts::default();
    observation.retain(
        "unobserved".into(),
        receipt,
        Arc::new(AtomicBool::new(true)),
        Duration::from_secs(30),
    );
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::task::yield_now().await;
    assert_eq!(source.active.load(Ordering::SeqCst), 0);
    assert!(source.unknown.load(Ordering::SeqCst));
    assert!(source.uncertain_with_owner.load(Ordering::SeqCst));
}
