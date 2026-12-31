use futures::FutureExt as _;

use super::*;

fn running(queue: &AdmissionQueue) -> (usize, usize, usize) {
    let state = queue.lock();
    (
        state.running,
        state.running_by_caller.len(),
        state.waiting.len(),
    )
}

#[tokio::test]
async fn a_lone_caller_uses_the_whole_capacity() {
    let queue = AdmissionQueue::new(3);
    let held: Vec<_> = (0..3)
        .map(|_| {
            queue
                .admit(Some("only"), false)
                .now_or_never()
                .expect("free")
        })
        .collect();
    assert!(queue.admit(Some("only"), false).now_or_never().is_none());
    assert_eq!(running(&queue), (3, 1, 0), "the abandoned wait is gone");
    drop(held);
    assert_eq!(running(&queue), (0, 0, 0), "finished callers are forgotten");
}

#[tokio::test]
async fn a_freed_runner_goes_to_the_caller_with_the_fewest_running() {
    let queue = AdmissionQueue::new(3);
    let mut held: Vec<_> = (0..3)
        .map(|_| queue.admit(Some("busy"), false).now_or_never().unwrap())
        .collect();
    let mut queued: Vec<_> = (0..20)
        .map(|_| Box::pin(queue.admit(Some("busy"), false)))
        .collect();
    for wait in &mut queued {
        assert!(futures::poll!(wait).is_pending());
    }
    let mut other = Box::pin(queue.admit(Some("other"), false));
    let mut operator = Box::pin(queue.admit(None, false));
    assert!(futures::poll!(&mut other).is_pending());
    assert!(futures::poll!(&mut operator).is_pending());

    drop(held.pop());
    let other = other.now_or_never().expect("first in turn");
    drop(held.pop());
    let operator = operator.now_or_never().expect("second in turn");
    assert!(futures::poll!(&mut queued[0]).is_pending());

    // With nobody else waiting, the queue goes on in order.
    drop(other);
    let next = queued.remove(0).now_or_never().expect("oldest first");
    assert!(futures::poll!(&mut queued[0]).is_pending());
    drop((next, operator, held, queued));
    assert_eq!(running(&queue), (0, 0, 0));
}

#[tokio::test]
async fn an_execution_that_goes_first_passes_the_queue_and_finds_room_after() {
    let queue = AdmissionQueue::new(16);
    let mut held: Vec<_> = (0..16)
        .map(|_| queue.admit(Some("busy"), false).now_or_never().unwrap())
        .collect();
    let mut idle = Box::pin(queue.admit(Some("idle"), false));
    let mut first = Box::pin(queue.admit(Some("busy"), true));
    assert!(futures::poll!(&mut idle).is_pending());
    assert!(futures::poll!(&mut first).is_pending());
    drop(held.pop());
    assert!(futures::poll!(&mut idle).is_pending());
    let first = first.now_or_never().expect("ahead of who runs less");

    // From now on two of the 16 stay free of the others.
    drop(first);
    assert!(futures::poll!(&mut idle).is_pending());
    drop(held.pop());
    assert!(futures::poll!(&mut idle).is_pending());
    let again = queue.admit(Some("busy"), true).now_or_never();
    let more = queue.admit(Some("busy"), true).now_or_never();
    assert!(again.is_some() && more.is_some(), "kept free for it");
    assert!(queue.admit(Some("busy"), true).now_or_never().is_none());
    drop(held.pop());
    let idle = idle.now_or_never().expect("then the others go on");
    assert!(queue.admit(None, false).now_or_never().is_none());
    drop((again, more, idle, held));
    assert_eq!(running(&queue), (0, 0, 0));
}

#[tokio::test]
async fn an_admission_whose_waiter_left_passes_to_the_next() {
    let queue = AdmissionQueue::new(1);
    let held = queue.admit(None, false).await;
    let mut gone: Vec<_> = (0..50)
        .map(|_| Box::pin(queue.admit(Some("a"), false)))
        .collect();
    for wait in &mut gone {
        assert!(futures::poll!(wait).is_pending());
    }
    let mut last = Box::pin(queue.admit(Some("b"), false));
    assert!(futures::poll!(&mut last).is_pending());
    // The first is admitted but dropped before it is polled again.
    drop(held);
    drop(gone);
    assert!(last.now_or_never().is_some());
    assert_eq!(running(&queue), (0, 0, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capacity_is_never_exceeded_nor_lost() {
    let queue = AdmissionQueue::new(4);
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..400_u64 {
        let queue = Arc::clone(&queue);
        tasks.spawn(async move {
            let caller = format!("caller-{}", index % 7);
            let wait = queue.admit(Some(&caller), index % 5 == 0);
            // Some give up while they wait.
            let limit = std::time::Duration::from_millis(if index % 3 == 0 { 2 } else { 5_000 });
            let admitted = tokio::time::timeout(limit, wait).await;
            assert!(running(&queue).0 <= 4);
            if admitted.is_ok() {
                tokio::time::sleep(std::time::Duration::from_micros(200)).await;
            }
            drop(admitted);
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
    }
    assert_eq!(running(&queue), (0, 0, 0));
}
