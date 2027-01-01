//! What Labby remembers about people who open public links, in memory only: a
//! restart forgets it, and a visitor then starts over.

use std::{
    collections::HashMap,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const TRIES_WINDOW: Duration = Duration::from_secs(600);
/// Passwords one link takes in one window, from everyone together: the address
/// of a visitor behind a proxy says nothing certain.
const MAX_TRIES: u32 = 30;
const SIGN_IN_TIME: Duration = Duration::from_secs(600);
const MAX_SIGN_INS: usize = 1_000;

/// A visitor who was sent to the sign-in provider.
#[derive(Clone)]
pub(crate) struct PendingVisit {
    pub(crate) slug: String,
    pub(crate) link_id: String,
    /// Also in a cookie, so that only the same browser can use the result.
    pub(crate) nonce: String,
    /// They asked to save the file, not to see it.
    pub(crate) download: bool,
    pub(crate) sign_in: labby_auth::visitor::PendingVisitor,
}

#[derive(Default)]
pub(crate) struct LinkVisits {
    tries: Mutex<HashMap<String, (Instant, u32)>>,
    sign_ins: Mutex<HashMap<String, (Instant, PendingVisit)>>,
    can_sign_in: AtomicBool,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl LinkVisits {
    /// Say that this Labby has a sign-in that vouches for email domains.
    pub(crate) fn allow_sign_in(&self) {
        self.can_sign_in.store(true, Ordering::Relaxed);
    }

    pub(crate) fn can_sign_in(&self) -> bool {
        self.can_sign_in.load(Ordering::Relaxed)
    }

    /// Count a password before it is checked, so that many at once cannot get
    /// past the limit. `false` when the link takes no more for now.
    pub(crate) fn may_try(&self, link_id: &str) -> bool {
        let mut tries = locked(&self.tries);
        tries.retain(|_, (since, _)| since.elapsed() < TRIES_WINDOW);
        let (_, count) = tries
            .entry(link_id.to_owned())
            .or_insert_with(|| (Instant::now(), 0));
        if *count >= MAX_TRIES {
            return false;
        }
        *count += 1;
        true
    }

    /// The password was right, so it does not count.
    pub(crate) fn try_was_right(&self, link_id: &str) {
        if let Some((_, count)) = locked(&self.tries).get_mut(link_id) {
            *count = count.saturating_sub(1);
        }
    }

    /// `false` when too many people are signing in already.
    pub(crate) fn keep_sign_in(&self, state: String, visit: PendingVisit) -> bool {
        let mut sign_ins = locked(&self.sign_ins);
        sign_ins.retain(|_, (since, _)| since.elapsed() < SIGN_IN_TIME);
        if sign_ins.len() >= MAX_SIGN_INS {
            return false;
        }
        sign_ins.insert(state, (Instant::now(), visit));
        true
    }

    /// The sign-in that `state` stands for. It comes back once.
    pub(crate) fn take_sign_in(&self, state: &str) -> Option<PendingVisit> {
        locked(&self.sign_ins)
            .remove(state)
            .filter(|(since, _)| since.elapsed() < SIGN_IN_TIME)
            .map(|(_, visit)| visit)
    }
}

#[cfg(test)]
mod tests;
