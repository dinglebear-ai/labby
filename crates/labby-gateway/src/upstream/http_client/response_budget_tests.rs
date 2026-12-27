use std::sync::atomic::Ordering;

use super::*;

const HALF: usize = 512 * 1024;

fn class() -> ClassBudget {
    // A total of three responses of 1 MiB, of which one upstream gets two.
    ClassBudget::new(3 * MIB, 2 * MIB, MIB)
}

fn reservation(budget: &ClientBudget) -> ResponseReservation {
    ResponseReservation::new(budget.clone(), true)
}

fn free(limit: &Limit) -> (usize, usize) {
    (
        limit.pool.available_permits(),
        limit.finisher.available_permits(),
    )
}

fn assert_nothing_held(class: &ClassBudget, client: &ClientBudget) {
    for limit in [&class.total, &client.share] {
        assert_eq!(free(limit), (limit.pool_permits, 1));
    }
}

#[tokio::test(start_paused = true)]
async fn one_upstream_cannot_reserve_more_than_its_share() {
    let class = class();
    let busy = class.client(Some("busy"), MIB);
    let mut held = [reservation(&busy), reservation(&busy)];
    for response in &mut held {
        response.grow_to(MIB).await.unwrap();
    }
    // A second connection of the same upstream shares the same limit.
    let reconnected = class.client(Some("busy"), MIB);
    assert!(matches!(
        reservation(&reconnected).grow_to(1).await,
        Err(CappedResponseBodyError::BudgetExhausted)
    ));
    let mut other = reservation(&class.client(Some("other"), MIB));
    other.grow_to(MIB).await.expect("another upstream has room");

    drop(held);
    reservation(&reconnected).grow_to(MIB).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_waiting_upstream_does_not_hold_up_another() {
    let class = class();
    let busy = class.client(Some("busy"), MIB);
    let mut full = reservation(&busy);
    full.grow_to(2 * MIB).await.unwrap();
    let mut queued = reservation(&busy);
    let mut waiting = Box::pin(queued.grow_to(MIB));
    assert!(futures::poll!(&mut waiting).is_pending());

    let mut other = reservation(&class.client(Some("other"), MIB));
    let started = tokio::time::Instant::now();
    other.grow_to(MIB).await.unwrap();
    assert!(started.elapsed().is_zero(), "admitted without waiting");
}

#[tokio::test(start_paused = true)]
async fn growth_reserves_only_the_difference_and_failure_leaks_nothing() {
    let class = class();
    let client = class.client(None, MIB);
    let mut first = reservation(&client);
    for bytes in [0, 1, HALF, HALF, 100, MIB] {
        first.grow_to(bytes).await.unwrap();
    }
    assert_eq!(free(&class.total), (1024, 1));
    assert_eq!(free(&client.share), (0, 1));

    // The total is what runs out here: the share taken first goes back.
    let mut hog = reservation(&class.client(None, MIB));
    hog.grow_to(2 * MIB).await.unwrap();
    assert_eq!(free(&class.total), (0, 0));
    assert!(reservation(&client).grow_to(HALF).await.is_err());
    assert_eq!(free(&client.share), (0, 1));
    drop((hog, first));
    assert_nothing_held(&class, &client);
}

#[tokio::test(start_paused = true)]
async fn a_raised_response_limit_still_fits_one_response() {
    let class = class();
    for max_bytes in [3 * MIB, 5 * MIB] {
        let mut response = reservation(&class.client(None, max_bytes));
        response.grow_to(max_bytes).await.unwrap();
        assert_eq!(free(&class.total), (0, 0));
    }
}

/// Eight answers of 10 MiB from each upstream grow side by side, a chunk
/// at a time. Returns how many completed and the most bytes held at once.
async fn grow_together(upstreams: usize) -> (usize, usize) {
    let held = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let class = ClassBudget::new(
        AGGREGATE_RESPONSE_BUDGET_BYTES,
        CALL_SHARE_BYTES,
        CALL_HEADROOM_BYTES,
    );
    let mut answers = tokio::task::JoinSet::new();
    for upstream in 0..upstreams {
        let client = class.client(Some(&upstream.to_string()), 24 * MIB);
        for _ in 0..8 {
            let (held, peak) = (Arc::clone(&held), Arc::clone(&peak));
            let mut answer = reservation(&client);
            answers.spawn(async move {
                const CHUNK: usize = 64 * 1024;
                for received in (CHUNK..=10 * MIB).step_by(CHUNK) {
                    if answer.grow_to(received).await.is_err() {
                        held.fetch_sub(received - CHUNK, Ordering::SeqCst);
                        return false;
                    }
                    let now = held.fetch_add(CHUNK, Ordering::SeqCst) + CHUNK;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                }
                held.fetch_sub(10 * MIB, Ordering::SeqCst);
                true
            });
        }
    }
    let completed = answers.join_all().await.into_iter().filter(|ok| *ok);
    let completed = completed.count();
    assert_eq!(free(&class.total), (class.total.pool_permits, 1));
    (completed, peak.load(Ordering::SeqCst))
}

#[tokio::test(start_paused = true)]
async fn answers_larger_together_than_a_limit_finish_in_turn() {
    for (upstreams, limit) in [
        (1, CALL_SHARE_BYTES),
        (2, AGGREGATE_RESPONSE_BUDGET_BYTES),
        (5, AGGREGATE_RESPONSE_BUDGET_BYTES),
    ] {
        let started = tokio::time::Instant::now();
        let (completed, peak) = grow_together(upstreams).await;
        assert_eq!(completed, upstreams * 8, "{upstreams} upstreams");
        assert!(started.elapsed().is_zero(), "nothing waited for a timeout");
        assert!(peak <= limit, "{upstreams} upstreams held {peak}");
    }
}

/// Whoever has the turn in the total has the turn in its share too, so
/// nothing keeps it from going on.
#[tokio::test(start_paused = true)]
async fn the_turn_in_the_total_comes_with_the_turn_in_the_share() {
    let class = ClassBudget::new(3 * MIB, 3 * MIB, MIB);
    let one = class.client(Some("one"), MIB);
    let two = class.client(Some("two"), MIB);
    let mut held = [reservation(&one), reservation(&two)];
    for response in &mut held {
        response.grow_to(MIB).await.unwrap();
    }
    // The shares have room, the total does not.
    let mut first = reservation(&one);
    first.grow_to(HALF).await.unwrap();
    assert_eq!(free(&class.total), (0, 0));
    assert_eq!(free(&one.share).1, 0);

    let mut waiting = reservation(&one);
    let mut growing = Box::pin(waiting.grow_to(HALF));
    assert!(futures::poll!(&mut growing).is_pending());
    first.grow_to(MIB).await.expect("nothing to wait for");
    drop(first);
    growing.await.expect("the turn passed on");
    drop((held, waiting));
    assert_nothing_held(&class, &one);
    assert_nothing_held(&class, &two);
}

#[tokio::test(start_paused = true)]
async fn the_turn_to_finish_passes_on_when_it_is_no_longer_needed() {
    let class = class();
    let client = class.client(None, MIB);
    let mut first = reservation(&client);
    first.grow_to(MIB).await.unwrap();
    let mut second = reservation(&client);
    second.grow_to(HALF).await.unwrap();
    assert_eq!(free(&client.share), (0, 0), "second uses the headroom");

    // The pool has room again, so the next chunk moves second into it.
    drop(first);
    second.grow_to(1).await.unwrap();
    assert_eq!(free(&client.share), (512, 1));
    drop(second);
    assert_nothing_held(&class, &client);
}

#[tokio::test(start_paused = true)]
async fn a_response_past_the_headroom_waits_for_the_pool() {
    let class = class();
    let client = class.client(None, 2 * MIB);
    let mut first = reservation(&client);
    first.grow_to(HALF).await.unwrap();
    let mut second = reservation(&client);
    second.grow_to(MIB + HALF).await.unwrap();
    // The headroom and the rest of the pool are used up.
    let mut growing = Box::pin(second.grow_to(2 * MIB));
    assert!(futures::poll!(&mut growing).is_pending());
    drop(first);
    growing.await.unwrap();
    drop(second);
    assert_nothing_held(&class, &client);
}

#[tokio::test(start_paused = true)]
async fn an_abandoned_wait_gives_everything_back() {
    let class = class();
    let client = class.client(None, 2 * MIB);
    let mut full = reservation(&client);
    full.grow_to(2 * MIB).await.unwrap();
    for held in [0, 1] {
        let mut waiting = reservation(&client);
        let mut growing = Box::pin(waiting.grow_to(MIB));
        assert!(futures::poll!(&mut growing).is_pending(), "{held}");
        drop(growing);
        drop(waiting);
    }
    let timed_out = reservation(&client).grow_to(1).await;
    assert!(timed_out.is_err());
    drop(full);
    assert_nothing_held(&class, &client);
}

#[tokio::test(start_paused = true)]
async fn an_endless_stream_never_takes_the_turn_to_finish() {
    let budgets = ResponseBudgets {
        call: class().client(None, MIB),
        control: class().client(None, MIB),
    };
    let mut call = budgets.reservation(ResponseClass::Call);
    call.grow_to(MIB).await.unwrap();
    let mut stream = budgets.reservation(ResponseClass::Subscription);
    assert!(stream.grow_to(1).await.is_err());
    assert_eq!(free(&budgets.call.share), (0, 1));
    let mut next = budgets.reservation(ResponseClass::Call);
    next.grow_to(MIB).await.expect("a call can still finish");
}

#[test]
fn connections_of_one_upstream_share_their_budgets() {
    let first = ResponseBudgets::for_upstream("share-fixture", MIB);
    let second = ResponseBudgets::for_upstream("share-fixture", MIB);
    let other = ResponseBudgets::for_upstream("other-share-fixture", MIB);
    for (a, b, c) in [
        (&first.call, &second.call, &other.call),
        (&first.control, &second.control, &other.control),
    ] {
        assert!(Arc::ptr_eq(&a.share, &b.share));
        assert!(!Arc::ptr_eq(&a.share, &c.share));
        assert!(Arc::ptr_eq(&a.total, &c.total));
    }
    assert!(!Arc::ptr_eq(&first.call.total, &first.control.total));
}

#[test]
fn closed_connections_leave_no_share_behind() {
    let class = class();
    for upstream in 0..100 {
        drop(class.client(Some(&upstream.to_string()), MIB));
    }
    assert_eq!(class.shares.lock().unwrap().len(), 1);
}

#[test]
fn connection_upkeep_and_cancellation_are_control_traffic() {
    for (method, class) in [
        ("tools/list", ResponseClass::Control),
        ("initialize", ResponseClass::Control),
        ("notifications/cancelled", ResponseClass::Control),
        (
            MCP_RELAY_CANCELLATION_REQUEST_METHOD,
            ResponseClass::Control,
        ),
        ("tools/call", ResponseClass::Call),
        ("resources/read", ResponseClass::Call),
        ("subscriptions/listen", ResponseClass::Subscription),
        ("events/stream", ResponseClass::Subscription),
    ] {
        let header = HeaderValue::from_static(method);
        assert_eq!(ResponseClass::for_method(Some(&header)), class, "{method}");
    }
    assert_eq!(ResponseClass::for_method(None), ResponseClass::Call);
}
