//! Leaves something that keeps failing alone for a while, then tries it with
//! one call before it lets all through again. The waits are the gateway's own
//! (`labby_runtime::backoff`): 1 second at first, doubling to a minute, each a
//! fifth longer or shorter at random so that machines do not all come back at
//! once. A longer wait the other side asks for wins.

use std::time::{Duration, Instant};

use labby_runtime::backoff::{jitter_delay, reprobe_backoff};
use serde_json::{Value, json};

/// The longest wait another Labby can ask for.
const LONGEST: Duration = Duration::from_mins(15);

/// How long to wait before try number `failures` (from 1), or longer if the
/// other side asked for `asked`.
pub(super) fn wait_after(failures: u32, asked: Option<Duration>) -> Duration {
    let seed = u64::from(uuid::Uuid::new_v4().as_fields().0);
    let wait = jitter_delay(reprobe_backoff(failures.saturating_sub(1)), seed);
    // Never earlier than asked, and not all at the same moment.
    let asked = asked.map(|asked| {
        let asked = asked.min(LONGEST);
        asked + Duration::from_millis(u64::from(seed as u32) % 1000)
    });
    wait.max(asked.unwrap_or_default())
}

/// Why a call is not made now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Open {
    pub(super) reason: String,
    pub(super) retry_in: Duration,
}

#[derive(Debug, Default)]
pub(super) struct Breaker {
    failures: u32,
    reason: String,
    retry_at: Option<Instant>,
    /// Whether the other side asked for this wait.
    asked: bool,
    /// Until when the one call that tries it out may take. A call that was
    /// given up in between does not say how it went, so this ends by itself.
    trying_until: Option<Instant>,
}

impl Breaker {
    /// Whether a call that takes up to `takes` can be made now.
    pub(super) fn check(&mut self, now: Instant, takes: Duration) -> Result<(), Open> {
        let Some(retry_at) = self.retry_at else {
            return Ok(());
        };
        let until = self.trying_until.unwrap_or(retry_at).max(retry_at);
        if until > now {
            return Err(Open {
                reason: self.reason.clone(),
                retry_in: until - now,
            });
        }
        self.trying_until = Some(now + takes);
        Ok(())
    }

    /// A call failed. Returns how long nothing is tried.
    pub(super) fn failed(
        &mut self,
        now: Instant,
        reason: impl Into<String>,
        asked: Option<Duration>,
    ) -> Duration {
        self.failures = self.failures.saturating_add(1);
        self.reason = reason.into();
        let wait = wait_after(self.failures, asked);
        self.retry_at = Some(now + wait);
        self.asked = asked.is_some();
        self.trying_until = None;
        wait
    }

    /// Whether the last call went well, or none was made yet.
    pub(super) fn is_well(&self) -> bool {
        self.retry_at.is_none()
    }

    /// A call went well. Returns whether that ended a run of failures.
    pub(super) fn succeeded(&mut self) -> bool {
        std::mem::take(self).failures > 0
    }

    /// The other side was reached in another way, so calls go through again.
    /// Not while it asked to be left alone.
    pub(super) fn reached(&mut self) {
        if !self.asked {
            *self = Self::default();
        }
    }

    /// Try again with the next call, because somebody asked to.
    pub(super) fn retry_now(&mut self) {
        if self.retry_at.is_some() {
            self.retry_at = Some(Instant::now());
            self.trying_until = None;
        }
    }

    /// What a person sees of it.
    pub(super) fn view(&self, now: Instant) -> Value {
        let Some(retry_at) = self.retry_at else {
            return json!({ "state": "closed" });
        };
        let state = if retry_at > now { "open" } else { "half_open" };
        json!({
            "state": state,
            "failures": self.failures,
            "reason": self.reason,
            "retry_in_seconds": seconds(retry_at.saturating_duration_since(now)),
        })
    }
}

/// Whole seconds, never fewer than are left.
pub(super) fn seconds(wait: Duration) -> u64 {
    wait.as_millis()
        .div_ceil(1000)
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAKES: Duration = Duration::from_secs(10);

    #[test]
    fn waits_grow_vary_and_follow_what_the_other_side_asks() {
        for (failures, middle) in [(1, 1.0), (2, 2.0), (3, 4.0), (9, 60.0)] {
            let wait = wait_after(failures, None).as_secs_f64();
            assert!(
                (middle * 0.8..=middle * 1.2).contains(&wait),
                "{failures}: {wait}"
            );
        }
        let asked = wait_after(1, Some(Duration::from_secs(30)));
        assert!((30.0..31.0).contains(&asked.as_secs_f64()), "{asked:?}");
        let endless = wait_after(1, Some(Duration::from_hours(100)));
        assert!(endless <= LONGEST + Duration::from_secs(1));
    }

    #[test]
    fn one_call_tries_it_out_before_the_rest_follow() {
        let mut breaker = Breaker::default();
        let start = Instant::now();
        assert!(breaker.check(start, TAKES).is_ok());
        let wait = breaker.failed(start, "refused", None);
        assert_eq!(breaker.view(start)["state"], "open");
        let open = breaker.check(start, TAKES).unwrap_err();
        assert_eq!((open.reason.as_str(), open.retry_in), ("refused", wait));

        let later = start + wait;
        assert_eq!(breaker.view(later)["state"], "half_open");
        assert!(breaker.check(later, TAKES).is_ok());
        assert!(breaker.check(later, TAKES).is_err());
        // The one that tried never said how it went.
        assert!(breaker.check(later + TAKES, TAKES).is_ok());
        assert!(breaker.succeeded());
        assert!(!breaker.succeeded());
        assert_eq!(breaker.view(later), json!({ "state": "closed" }));
    }

    #[test]
    fn a_person_can_have_it_tried_at_once() {
        let mut breaker = Breaker::default();
        breaker.failed(Instant::now(), "away", Some(Duration::from_mins(5)));
        breaker.retry_now();
        assert!(breaker.check(Instant::now(), TAKES).is_ok());
    }

    #[test]
    fn a_connection_ends_the_wait_unless_it_was_asked_for() {
        let now = Instant::now();
        let mut breaker = Breaker::default();
        breaker.failed(now, "away", None);
        breaker.reached();
        assert!(breaker.check(now, TAKES).is_ok());
        breaker.failed(now, "busy", Some(Duration::from_secs(30)));
        breaker.reached();
        assert_eq!(breaker.check(now, TAKES).unwrap_err().reason, "busy");
    }
}
