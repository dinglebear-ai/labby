use super::*;
use std::time::Duration;

#[tokio::test]
async fn local_relay_tasks_cancel_join_and_refuse_new_admission() {
    struct Completed(Option<tokio::sync::oneshot::Sender<()>>);
    impl Drop for Completed {
        fn drop(&mut self) {
            if let Some(done) = self.0.take() {
                let _ = done.send(());
            }
        }
    }

    let tasks = LocalTasks::default();
    let (started, entered) = tokio::sync::oneshot::channel();
    let (finished, done) = tokio::sync::oneshot::channel();
    assert!(tasks.spawn(async move {
        let _completed = Completed(Some(finished));
        started.send(()).unwrap();
        std::future::pending::<()>().await;
    }));
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .unwrap()
        .unwrap();
    assert!(tasks.close_and_wait(Duration::from_secs(5)).await);
    tokio::time::timeout(Duration::from_secs(5), done)
        .await
        .unwrap()
        .unwrap();
    assert!(!tasks.spawn(async { panic!("closed relay must not launch a worker") }));
    assert!(tasks.close_and_wait(Duration::from_secs(5)).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_relay_join_deadline_does_not_claim_a_blocked_worker_settled() {
    let tasks = LocalTasks::default();
    let (started, entered) = tokio::sync::oneshot::channel();
    let (finish, wait) = std::sync::mpsc::channel();
    assert!(tasks.spawn(async move {
        started.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
    }));
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .unwrap()
        .unwrap();
    // Ordinary cancellation cannot preempt a synchronous operation. Report
    // unknown and keep admission closed while its actual task remains owned.
    assert!(!tasks.close_and_wait(Duration::from_millis(10)).await);
    assert!(!tasks.spawn(async {}));
    finish.send(()).unwrap();
    assert!(tasks.close_and_wait(Duration::from_secs(5)).await);
}
