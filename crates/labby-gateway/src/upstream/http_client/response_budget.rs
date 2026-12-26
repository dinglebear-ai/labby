//! Memory admission for upstream HTTP responses.
//!
//! A response reserves the bytes it has actually delivered, never its size
//! limit, so a slow or idle answer costs only what it buffers. Two limits
//! apply to each reservation: a process-wide total, and a share per upstream
//! that is smaller than the total, so one upstream's answers cannot use up
//! what the others need. Connection upkeep (connect, heartbeat, catalog
//! listings) draws on a total of its own: call traffic, however heavy, cannot
//! make a healthy upstream look disconnected.
//!
//! Responses grow while they hold what they already reserved, so a full limit
//! could leave them all waiting for each other. Each limit therefore keeps
//! some headroom that only one response at a time may use: large answers that
//! arrive together finish one after another.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::Duration;

use reqwest::header::HeaderValue;
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};

use super::CappedResponseBodyError;
use crate::MCP_RELAY_CANCELLATION_REQUEST_METHOD;

const MIB: usize = 1024 * 1024;
pub(super) const RESPONSE_BUDGET_QUANTUM: usize = 1024;
/// Process-wide total for call, read and stream responses.
pub(super) const AGGREGATE_RESPONSE_BUDGET_BYTES: usize = 80 * MIB;
/// One upstream's share of that total: two responses at the default 24 MiB
/// transport ceiling, leaving room for one from any other upstream.
const CALL_SHARE_BYTES: usize = 56 * MIB;
/// Part of the total and of each share that one response at a time may use to
/// finish: more than the default 10 MiB limit of an ordinary answer.
const CALL_HEADROOM_BYTES: usize = 16 * MIB;
/// The same three limits for connection upkeep.
const CONTROL_BUDGET_BYTES: usize = 48 * MIB;
const CONTROL_SHARE_BYTES: usize = 24 * MIB;
const CONTROL_HEADROOM_BYTES: usize = 8 * MIB;
/// Bound the wait so a full budget cannot stall a caller without a deadline.
pub(super) const RESPONSE_BUDGET_WAIT: Duration = Duration::from_secs(1);

static CALL_BUDGET: LazyLock<ClassBudget> = LazyLock::new(|| {
    ClassBudget::new(
        AGGREGATE_RESPONSE_BUDGET_BYTES,
        CALL_SHARE_BYTES,
        CALL_HEADROOM_BYTES,
    )
});
static CONTROL_BUDGET: LazyLock<ClassBudget> = LazyLock::new(|| {
    ClassBudget::new(
        CONTROL_BUDGET_BYTES,
        CONTROL_SHARE_BYTES,
        CONTROL_HEADROOM_BYTES,
    )
});

/// Which total a response draws on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResponseClass {
    Call,
    /// A stream without an end. It draws on the call total, but never on the
    /// headroom that a response gives back by finishing.
    Subscription,
    Control,
}

impl ResponseClass {
    /// Class of the response to a POST carrying METHOD. Anything not known to
    /// be connection upkeep is call traffic.
    pub(super) fn for_method(method: Option<&HeaderValue>) -> Self {
        match method.map(HeaderValue::as_bytes) {
            Some(
                b"initialize"
                | b"server/discover"
                | b"ping"
                | b"tools/list"
                | b"resources/list"
                | b"resources/templates/list"
                | b"prompts/list"
                | b"skills/list",
            ) => Self::Control,
            // Cancelling frees what a call holds, so it cannot wait for calls.
            Some(method)
                if method == MCP_RELAY_CANCELLATION_REQUEST_METHOD.as_bytes()
                    || method.starts_with(b"notifications/") =>
            {
                Self::Control
            }
            Some(b"subscriptions/listen" | b"events/stream") => Self::Subscription,
            _ => Self::Call,
        }
    }
}

fn permits_for(bytes: usize) -> usize {
    bytes.div_ceil(RESPONSE_BUDGET_QUANTUM).max(1)
}

/// A number of permits, part of which only one response at a time may use.
struct Limit {
    pool: Arc<Semaphore>,
    pool_permits: usize,
    headroom_permits: usize,
    /// The turn to use the headroom.
    finisher: Arc<Semaphore>,
}

impl Limit {
    fn new(permits: usize, headroom_permits: usize) -> Self {
        let pool_permits = permits - headroom_permits;
        Self {
            pool: Arc::new(Semaphore::new(pool_permits)),
            pool_permits,
            headroom_permits,
            finisher: Arc::new(Semaphore::new(1)),
        }
    }

    async fn turn(&self) -> Result<OwnedSemaphorePermit, AcquireError> {
        Arc::clone(&self.finisher).acquire_owned().await
    }
}

/// What one response holds of a [`Limit`], released when dropped.
#[derive(Default)]
struct Held {
    pooled: Option<OwnedSemaphorePermit>,
    finisher: Option<OwnedSemaphorePermit>,
}

impl Held {
    fn pooled(&self) -> usize {
        self.pooled
            .as_ref()
            .map_or(0, OwnedSemaphorePermit::num_permits)
    }

    fn add(&mut self, permits: OwnedSemaphorePermit) {
        match &mut self.pooled {
            Some(pooled) => pooled.merge(permits),
            None => self.pooled = Some(permits),
        }
    }

    /// Permits of LIMIT that the pool has yet to give for REQUIRED permits, or
    /// for all of LIMIT when that is less.
    fn missing(&self, limit: &Limit, required: usize) -> usize {
        required
            .min(limit.pool_permits + limit.headroom_permits)
            .saturating_sub(self.pooled())
    }

    /// Cover REQUIRED permits of LIMIT. The headroom is used only while the
    /// pool is full, by the response that holds the turn; TURN waits for it.
    async fn grow_to(
        &mut self,
        limit: &Limit,
        required: usize,
        turn: impl Future<Output = Result<OwnedSemaphorePermit, AcquireError>>,
        may_finish: bool,
    ) -> Result<(), AcquireError> {
        let missing = self.missing(limit, required);
        if missing == 0 {
            return Ok(());
        }
        match Arc::clone(&limit.pool).try_acquire_many_owned(as_permits(missing)) {
            Ok(permits) => self.add(permits),
            Err(_) if self.finisher.is_some() => self.finish(limit, missing).await?,
            Err(_) => tokio::select! {
                biased;
                permits = Arc::clone(&limit.pool).acquire_many_owned(as_permits(missing)) => {
                    self.add(permits?);
                }
                turn = turn, if may_finish => {
                    self.finisher = Some(turn?);
                    self.finish(limit, missing).await?;
                }
            },
        }
        Ok(())
    }

    async fn take_turn(&mut self, limit: &Limit) -> Result<(), AcquireError> {
        if self.finisher.is_none() {
            self.finisher = Some(limit.turn().await?);
        }
        Ok(())
    }

    /// Pass the turn on once the pool covers REQUIRED permits.
    fn pass_unneeded_turn(&mut self, limit: &Limit, required: usize) {
        if self.missing(limit, required) == 0 {
            self.finisher = None;
        }
    }

    /// With the turn held, wait only for what the headroom does not cover.
    async fn finish(&mut self, limit: &Limit, missing: usize) -> Result<(), AcquireError> {
        let uncovered = missing.saturating_sub(limit.headroom_permits);
        if uncovered > 0 {
            let permits = Arc::clone(&limit.pool).acquire_many_owned(as_permits(uncovered));
            self.add(permits.await?);
        }
        Ok(())
    }
}

fn as_permits(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// One class's total and the live shares of the upstreams drawing on it.
struct ClassBudget {
    total: Arc<Limit>,
    share_permits: usize,
    shares: Mutex<HashMap<String, Weak<Limit>>>,
}

impl ClassBudget {
    /// HEADROOM_BYTES are part of the total and of each share.
    fn new(total_bytes: usize, share_bytes: usize, headroom_bytes: usize) -> Self {
        let total = Limit::new(permits_for(total_bytes), permits_for(headroom_bytes));
        Self {
            total: Arc::new(total),
            share_permits: permits_for(share_bytes),
            shares: Mutex::default(),
        }
    }

    /// The budget UPSTREAM's clients reserve from; an unnamed client gets a
    /// share of its own. A share always fits one response of MAX_BYTES, so an
    /// operator-raised response limit stays usable.
    fn client(&self, upstream: Option<&str>, max_bytes: usize) -> ClientBudget {
        let headroom = self.total.headroom_permits;
        let permits = self
            .share_permits
            .max(permits_for(max_bytes))
            .min(self.total.pool_permits + headroom);
        let new_share = || Arc::new(Limit::new(permits, headroom));
        let share = match upstream {
            None => new_share(),
            Some(upstream) => {
                let mut shares = self.shares.lock().unwrap_or_else(PoisonError::into_inner);
                match shares.get(upstream).and_then(Weak::upgrade) {
                    Some(share) => share,
                    None => {
                        shares.retain(|_, share| share.strong_count() > 0);
                        let share = new_share();
                        shares.insert(upstream.to_owned(), Arc::downgrade(&share));
                        share
                    }
                }
            }
        };
        ClientBudget {
            total: Arc::clone(&self.total),
            share,
        }
    }
}

#[derive(Clone)]
struct ClientBudget {
    total: Arc<Limit>,
    share: Arc<Limit>,
}

/// The budgets one HTTP client reserves its responses from.
#[derive(Clone)]
pub(super) struct ResponseBudgets {
    call: ClientBudget,
    control: ClientBudget,
}

impl ResponseBudgets {
    pub(super) fn unnamed(max_bytes: usize) -> Self {
        Self::new(None, max_bytes)
    }

    pub(super) fn for_upstream(upstream: &str, max_bytes: usize) -> Self {
        Self::new(Some(upstream), max_bytes)
    }

    fn new(upstream: Option<&str>, max_bytes: usize) -> Self {
        Self {
            call: CALL_BUDGET.client(upstream, max_bytes),
            control: CONTROL_BUDGET.client(upstream, max_bytes),
        }
    }

    /// Every response of the client draws on TOTAL, with no smaller share and
    /// no headroom.
    #[cfg(test)]
    pub(super) fn fixed_for_tests(total: Arc<Semaphore>) -> Self {
        let all = permits_for(AGGREGATE_RESPONSE_BUDGET_BYTES);
        let budget = ClientBudget {
            total: Arc::new(Limit {
                pool: total,
                pool_permits: all,
                headroom_permits: 0,
                finisher: Arc::new(Semaphore::new(0)),
            }),
            share: Arc::new(Limit::new(all, 0)),
        };
        Self {
            call: budget.clone(),
            control: budget,
        }
    }

    /// An empty reservation for one response of CLASS.
    pub(super) fn reservation(&self, class: ResponseClass) -> ResponseReservation {
        let budget = match class {
            ResponseClass::Call | ResponseClass::Subscription => &self.call,
            ResponseClass::Control => &self.control,
        };
        ResponseReservation::new(budget.clone(), class != ResponseClass::Subscription)
    }
}

/// Bytes one response holds against its upstream's share and the total,
/// released together when dropped.
pub(super) struct ResponseReservation {
    budget: ClientBudget,
    may_finish: bool,
    required: usize,
    share: Held,
    total: Held,
}

impl ResponseReservation {
    fn new(budget: ClientBudget, may_finish: bool) -> Self {
        Self {
            budget,
            may_finish,
            required: 0,
            share: Held::default(),
            total: Held::default(),
        }
    }

    /// Hold at least BYTES, waiting a bounded time for the missing part. The
    /// share is taken first: an upstream over its share waits for its own
    /// responses and never queues ahead of another upstream for the total.
    /// Likewise the turn to finish in the total belongs only to a response that
    /// has the turn in its share, and keeps it: otherwise two upstreams could
    /// each hold the turn that the other one waits for.
    /// After an error the response cannot go on, and must drop this.
    pub(super) async fn grow_to(&mut self, bytes: usize) -> Result<(), CappedResponseBodyError> {
        self.required = self.required.max(permits_for(bytes));
        let (required, may_finish) = (self.required, self.may_finish);
        let ClientBudget { total, share } = &self.budget;
        let (held_total, held_share) = (&mut self.total, &mut self.share);
        tokio::time::timeout(RESPONSE_BUDGET_WAIT, async {
            held_share
                .grow_to(share, required, share.turn(), may_finish)
                .await?;
            let turn = async {
                held_share.take_turn(share).await?;
                total.turn().await
            };
            held_total.grow_to(total, required, turn, may_finish).await
        })
        .await
        .map_err(|_| CappedResponseBodyError::BudgetExhausted)?
        .map_err(|_: AcquireError| CappedResponseBodyError::BudgetClosed)?;
        self.total.pass_unneeded_turn(total, required);
        if self.total.finisher.is_none() {
            self.share.pass_unneeded_turn(share, required);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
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
}
