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
#[path = "response_budget_tests.rs"]
mod tests;
