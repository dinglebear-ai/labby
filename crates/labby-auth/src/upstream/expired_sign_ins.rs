//! Sign-ins to upstream servers that stopped working.
//!
//! A sign-in has expired when the server had a stored credential for this
//! subject and that credential can no longer be used or renewed, so that only
//! the person can help. Never having signed in is not expiry. Nothing is
//! tested on purpose here: an expiry is noted when something next uses the
//! sign-in.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// An upstream, and the subject whose sign-in expired; `None` when one shared
/// credential ended for every subject of that upstream.
pub type SignInKey = (String, Option<String>);

/// Most expired sign-ins remembered at a time.
const MAX_EXPIRED: usize = 1_024;

/// The sign-ins that are expired now. Cheap to clone; clones share state.
#[derive(Clone, Default)]
pub struct ExpiredSignIns(Arc<Mutex<HashMap<SignInKey, bool>>>);

impl ExpiredSignIns {
    /// Each expired sign-in, and whether it was announced.
    fn known(&self) -> MutexGuard<'_, HashMap<SignInKey, bool>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn expired(&self, upstream: &str, subject: Option<&str>) {
        let key = (upstream.to_owned(), subject.map(str::to_owned));
        let mut known = self.known();
        if known.len() < MAX_EXPIRED || known.contains_key(&key) {
            known.entry(key).or_insert(false);
        }
    }

    /// A working sign-in may expire, and be announced, again.
    pub(super) fn works(&self, upstream: &str, subject: &str) {
        self.known().retain(|(name, expired), _| {
            name != upstream || expired.as_deref().is_some_and(|expired| expired != subject)
        });
    }

    /// Forget the sign-ins of servers that were removed or turned off.
    pub fn keep(&self, server: impl Fn(&str) -> bool) {
        self.known().retain(|(name, _), _| server(name));
    }

    /// Sign-ins that expired since the last call. Each is returned once, until
    /// it works again.
    #[must_use]
    pub fn take_new(&self) -> Vec<SignInKey> {
        let mut new: Vec<_> = self
            .known()
            .iter_mut()
            .filter_map(|(key, announced)| {
                (!std::mem::replace(announced, true)).then(|| key.clone())
            })
            .collect();
        new.sort();
        new
    }

    /// Every sign-in that was announced and does not work yet.
    #[must_use]
    pub fn announced(&self) -> Vec<SignInKey> {
        let mut announced: Vec<_> = self
            .known()
            .iter()
            .filter(|(_, announced)| **announced)
            .map(|(key, _)| key.clone())
            .collect();
        announced.sort();
        announced
    }

    /// Take over what an earlier process had announced, so that a restart does
    /// not announce it again.
    pub fn restore_announced(&self, keys: impl IntoIterator<Item = SignInKey>) {
        self.known()
            .extend(keys.into_iter().take(MAX_EXPIRED).map(|key| (key, true)));
    }
}

#[cfg(test)]
#[path = "expired_sign_ins_tests.rs"]
mod tests;
