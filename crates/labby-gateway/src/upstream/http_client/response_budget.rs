//! Memory admission for upstream HTTP responses.
//!
//! A response reserves the bytes it has actually delivered, never its size
//! limit, so a slow or idle answer costs only what it buffers. Two limits
//! apply to each reservation: a process-wide total, and a share per upstream
//! that is smaller than the total, so one upstream's answers cannot use up
//! what the others need. Connection upkeep (connect, heartbeat, catalog
//! listings) draws on a total of its own: call traffic, however heavy, cannot
//! make a healthy upstream look disconnected.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::Duration;

use reqwest::header::HeaderValue;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::CappedResponseBodyError;

const MIB: usize = 1024 * 1024;
pub(super) const RESPONSE_BUDGET_QUANTUM: usize = 1024;
/// Process-wide total for call, read and stream responses.
pub(super) const AGGREGATE_RESPONSE_BUDGET_BYTES: usize = 80 * MIB;
/// One upstream's share of that total: two responses at the default 24 MiB
/// transport ceiling, leaving room for one from any other upstream.
const CALL_SHARE_BYTES: usize = 56 * MIB;
/// Process-wide total for connection upkeep, and one upstream's share of it.
const CONTROL_BUDGET_BYTES: usize = 48 * MIB;
const CONTROL_SHARE_BYTES: usize = 24 * MIB;
/// Bound the wait so a full budget cannot stall a caller without a deadline.
pub(super) const RESPONSE_BUDGET_WAIT: Duration = Duration::from_secs(1);

static CALL_BUDGET: LazyLock<ClassBudget> =
    LazyLock::new(|| ClassBudget::new(AGGREGATE_RESPONSE_BUDGET_BYTES, CALL_SHARE_BYTES));
static CONTROL_BUDGET: LazyLock<ClassBudget> =
    LazyLock::new(|| ClassBudget::new(CONTROL_BUDGET_BYTES, CONTROL_SHARE_BYTES));

/// Which total a response draws on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResponseClass {
    Call,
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
            _ => Self::Call,
        }
    }
}

fn permits_for(bytes: usize) -> usize {
    bytes.div_ceil(RESPONSE_BUDGET_QUANTUM).max(1)
}

/// One class's total and the live shares of the upstreams drawing on it.
struct ClassBudget {
    total: Arc<Semaphore>,
    total_permits: usize,
    share_permits: usize,
    shares: Mutex<HashMap<String, Weak<Share>>>,
}

impl ClassBudget {
    fn new(total_bytes: usize, share_bytes: usize) -> Self {
        let total_permits = permits_for(total_bytes);
        Self {
            total: Arc::new(Semaphore::new(total_permits)),
            total_permits,
            share_permits: permits_for(share_bytes),
            shares: Mutex::default(),
        }
    }

    /// The budget UPSTREAM's clients reserve from; an unnamed client gets a
    /// share of its own. A share always fits one response of MAX_BYTES, so an
    /// operator-raised response limit stays usable.
    fn client(&self, upstream: Option<&str>, max_bytes: usize) -> ClientBudget {
        let permits = self
            .share_permits
            .max(permits_for(max_bytes))
            .min(self.total_permits);
        let new_share = || Arc::new(Share::new(permits));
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

struct Share {
    semaphore: Arc<Semaphore>,
    permits: usize,
}

impl Share {
    fn new(permits: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(permits)),
            permits,
        }
    }
}

#[derive(Clone)]
struct ClientBudget {
    total: Arc<Semaphore>,
    share: Arc<Share>,
}

/// The budgets one HTTP client reserves its responses from.
#[derive(Clone)]
pub(super) struct ResponseBudgets {
    call: ClientBudget,
    control: ClientBudget,
}

impl ResponseBudgets {
    pub(super) fn unnamed(max_bytes: usize) -> Self {
        Self {
            call: CALL_BUDGET.client(None, max_bytes),
            control: CONTROL_BUDGET.client(None, max_bytes),
        }
    }

    pub(super) fn for_upstream(upstream: &str, max_bytes: usize) -> Self {
        Self {
            call: CALL_BUDGET.client(Some(upstream), max_bytes),
            control: CONTROL_BUDGET.client(Some(upstream), max_bytes),
        }
    }

    /// Every response of the client draws on TOTAL, with no smaller share.
    #[cfg(test)]
    pub(super) fn fixed_for_tests(total: Arc<Semaphore>) -> Self {
        let budget = ClientBudget {
            total,
            share: Arc::new(Share::new(permits_for(AGGREGATE_RESPONSE_BUDGET_BYTES))),
        };
        Self {
            call: budget.clone(),
            control: budget,
        }
    }

    /// An empty reservation for one response of CLASS.
    pub(super) fn reservation(&self, class: ResponseClass) -> ResponseReservation {
        ResponseReservation {
            budget: match class {
                ResponseClass::Call => self.call.clone(),
                ResponseClass::Control => self.control.clone(),
            },
            held: None,
        }
    }
}

/// Bytes one response holds against its upstream's share and the total,
/// released together when dropped.
pub(super) struct ResponseReservation {
    budget: ClientBudget,
    held: Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)>,
}

impl ResponseReservation {
    /// Hold at least BYTES, waiting a bounded time for the missing part. The
    /// share is taken first: an upstream over its share waits for its own
    /// responses and never queues ahead of another upstream for the total.
    pub(super) async fn grow_to(&mut self, bytes: usize) -> Result<(), CappedResponseBodyError> {
        let held = self
            .held
            .as_ref()
            .map_or(0, |(share, _)| share.num_permits());
        let required = permits_for(bytes).min(self.budget.share.permits);
        let Some(missing) = required.checked_sub(held).filter(|missing| *missing > 0) else {
            return Ok(());
        };
        let missing = u32::try_from(missing).unwrap_or(u32::MAX);
        let acquire = async {
            let share = Arc::clone(&self.budget.share.semaphore)
                .acquire_many_owned(missing)
                .await?;
            let total = Arc::clone(&self.budget.total)
                .acquire_many_owned(missing)
                .await?;
            Ok::<_, tokio::sync::AcquireError>((share, total))
        };
        let (share, total) = tokio::time::timeout(RESPONSE_BUDGET_WAIT, acquire)
            .await
            .map_err(|_| CappedResponseBodyError::BudgetExhausted)?
            .map_err(|_| CappedResponseBodyError::BudgetClosed)?;
        match &mut self.held {
            Some((held_share, held_total)) => {
                held_share.merge(share);
                held_total.merge(total);
            }
            None => self.held = Some((share, total)),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF: usize = 512 * 1024;

    fn class() -> ClassBudget {
        // A total of three responses of 1 MiB, of which one upstream gets two.
        ClassBudget::new(3 * MIB, 2 * MIB)
    }

    fn reservation(budget: &ClientBudget) -> ResponseReservation {
        ResponseReservation {
            budget: budget.clone(),
            held: None,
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
        assert_eq!(class.total.available_permits(), 2 * 1024);

        // The total is what runs out here: the share taken first goes back.
        let hog = Arc::clone(&class.total).acquire_many_owned(2 * 1024);
        let hog = hog.await.unwrap();
        assert!(reservation(&client).grow_to(HALF).await.is_err());
        assert_eq!(client.share.semaphore.available_permits(), 1024);
        drop((hog, first));
        assert_eq!(class.total.available_permits(), 3 * 1024);
        assert_eq!(client.share.semaphore.available_permits(), 2 * 1024);
    }

    #[tokio::test(start_paused = true)]
    async fn a_raised_response_limit_still_fits_one_response() {
        let class = class();
        for max_bytes in [3 * MIB, 5 * MIB] {
            let mut response = reservation(&class.client(None, max_bytes));
            response.grow_to(max_bytes).await.unwrap();
            assert_eq!(class.total.available_permits(), 0);
        }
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
    fn only_connection_upkeep_is_control_traffic() {
        for (method, class) in [
            ("tools/list", ResponseClass::Control),
            ("initialize", ResponseClass::Control),
            ("tools/call", ResponseClass::Call),
            ("resources/read", ResponseClass::Call),
            ("subscriptions/listen", ResponseClass::Call),
        ] {
            let header = HeaderValue::from_static(method);
            assert_eq!(ResponseClass::for_method(Some(&header)), class, "{method}");
        }
        assert_eq!(ResponseClass::for_method(None), ResponseClass::Call);
    }
}
