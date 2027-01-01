//! Upstream checks made for Code Mode runs and raw tool listings: a heartbeat
//! of a connected upstream, or a connect of one that is not.
//!
//! A check runs in a task of its own and at most once at a time per upstream
//! and subject. A run decides how long to wait for it; the check itself ends
//! only by its own limit, so its outcome is recorded even when every run that
//! wanted it has gone, and the next run finds a known state to work with.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};
use tokio::sync::Semaphore;

use crate::upstream::pool::UpstreamPool;
use crate::upstream::types::UpstreamRuntimeOwner;
use labby_runtime::gateway_config::UpstreamConfig;

#[derive(Debug, Clone)]
pub(super) struct CodeModeReprobeFailure {
    pub(super) upstream: String,
    pub(super) message: String,
    /// A 429 or a hold (`UpstreamPool::connect_rate_limit_applies`).
    pub(super) rate_limited: bool,
}

impl CodeModeReprobeFailure {
    pub(super) fn new(upstream: &UpstreamConfig, message: String) -> Self {
        Self {
            rate_limited: UpstreamPool::connect_rate_limit_applies(upstream, &message),
            upstream: upstream.name.clone(),
            message,
        }
    }
}

type Outcome = Result<(), CodeModeReprobeFailure>;
pub(super) type UpstreamCheck = Shared<BoxFuture<'static, Outcome>>;

/// One definition of an upstream in one pool, seen as one subject. The check
/// keeps its pool alive, so the address cannot be reused while the key exists.
#[derive(Clone, PartialEq, Eq, Hash)]
struct CheckKey {
    pool_identity: usize,
    upstream: String,
    fingerprint: String,
    subject: Option<String>,
}

impl CheckKey {
    fn new(pool: &Arc<UpstreamPool>, upstream: &UpstreamConfig, subject: Option<String>) -> Self {
        Self {
            pool_identity: Arc::as_ptr(pool) as usize,
            upstream: upstream.name.clone(),
            fingerprint: crate::gateway::code_mode::catalog_cache::fingerprint(upstream),
            subject,
        }
    }
}

#[derive(Default)]
pub(super) struct UpstreamChecks {
    in_flight: Mutex<HashMap<CheckKey, UpstreamCheck>>,
}

/// Forgets a check when its task ends, by whatever route.
struct InFlight {
    checks: Arc<UpstreamChecks>,
    key: CheckKey,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.checks.lock().remove(&self.key);
    }
}

impl UpstreamChecks {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<CheckKey, UpstreamCheck>> {
        self.in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The check of the shared connection of UPSTREAM that is in progress.
    pub(super) fn in_progress(
        &self,
        pool: &Arc<UpstreamPool>,
        upstream: &UpstreamConfig,
    ) -> Option<UpstreamCheck> {
        self.lock()
            .get(&CheckKey::new(pool, upstream, None))
            .cloned()
    }

    /// Start a check of UPSTREAM unless one is in progress, and return it with
    /// whether this call started it. SUBJECT matters only to an OAuth upstream.
    /// CONNECTS limits how many checks of one run connect at the same time;
    /// `None` when the upstream is connected already.
    pub(super) fn start(
        self: &Arc<Self>,
        pool: &Arc<UpstreamPool>,
        upstream: &UpstreamConfig,
        subject: Option<&str>,
        owner: Option<&UpstreamRuntimeOwner>,
        connects: Option<Arc<Semaphore>>,
    ) -> (UpstreamCheck, bool) {
        let subject = upstream.oauth.as_ref().and(subject).map(ToOwned::to_owned);
        let key = CheckKey::new(pool, upstream, subject.clone());
        let mut in_flight = self.lock();
        if let Some(check) = in_flight.get(&key) {
            return (check.clone(), false);
        }
        let registration = InFlight {
            checks: Arc::clone(self),
            key: key.clone(),
        };
        let pool = Arc::clone(pool);
        let owner = owner.cloned();
        let checked = upstream.clone();
        let task = tokio::spawn(async move {
            let _registration = registration;
            let _connect = match connects {
                Some(connects) => connects.acquire_owned().await.ok(),
                None => None,
            };
            let outcome = if checked.oauth.is_some() {
                pool.ensure_tools_for_upstream(&checked, subject.as_deref(), owner.as_ref())
                    .await
            } else {
                pool.reprobe_tools_for_upstream_as(&checked, None, owner.as_ref())
                    .await
            };
            outcome
                .map(drop)
                .map_err(|error| CodeModeReprobeFailure::new(&checked, error.to_string()))
        });
        let upstream = upstream.clone();
        let check = async move {
            task.await.unwrap_or_else(|error| {
                Err(CodeModeReprobeFailure::new(
                    &upstream,
                    format!("upstream check did not finish: {error}"),
                ))
            })
        }
        .boxed()
        .shared();
        in_flight.insert(key, check.clone());
        (check, true)
    }
}
