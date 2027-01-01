//! Keeps @-mention searches cheap for the servers that answer them.
//!
//! The composer searches on each keystroke, so a server that hangs would be
//! asked again and again, and would hold the call slots its tools need.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::UpstreamPool;

/// Searches one server answers at a time.
const SEARCHES_PER_SERVER: usize = 2;
/// How long a server that did not answer in time is left out.
const COOL_DOWN: Duration = Duration::from_secs(30);
/// How often a typed search may contact servers that are not connected.
const WARM_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct MentionLimits {
    searches: Mutex<HashMap<String, Arc<Semaphore>>>,
    resting: Mutex<HashMap<String, Instant>>,
    warmed: Mutex<HashMap<BTreeSet<String>, Instant>>,
}

impl MentionLimits {
    fn rests(&self, upstream: &str) -> bool {
        self.resting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(upstream)
            .is_some_and(|since| since.elapsed() < COOL_DOWN)
    }

    fn searches(&self, upstream: &str) -> Arc<Semaphore> {
        Arc::clone(
            self.searches
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(upstream.to_owned())
                .or_insert_with(|| Arc::new(Semaphore::new(SEARCHES_PER_SERVER))),
        )
    }
}

impl UpstreamPool {
    /// Ask `upstream` to search for @-mentions within `limit`. `None` when it
    /// failed, was too slow, or was too slow a moment ago, and when `cancel`
    /// says that the person typed on: that is no fault of the server. `on_send`
    /// runs right before the search goes out.
    pub async fn search_mentions(
        &self,
        upstream: &str,
        search: CallToolRequestParams,
        limit: Duration,
        cancel: &CancellationToken,
        on_send: impl FnOnce() + Send,
    ) -> Option<CallToolResult> {
        if self.mention_limits.rests(upstream) {
            return None;
        }
        let deadline = tokio::time::Instant::now() + limit;
        let searches = self.mention_limits.searches(upstream);
        let turn = tokio::time::timeout_at(deadline, searches.acquire());
        let _turn = cancel.run_until_cancelled(turn).await?.ok()?.ok()?;
        // A hung server could have been found out while this one waited.
        if cancel.is_cancelled() || self.mention_limits.rests(upstream) {
            return None;
        }
        on_send();
        let started = tokio::time::Instant::now();
        let call = self.call_tool_once_classified(upstream, search, Some(cancel));
        if let Ok(answer) = tokio::time::timeout_at(deadline, call).await {
            return match answer?.ok()? {
                CallToolResponse::Complete(result) => Some(result),
                // A search has nobody to ask.
                _ => None,
            };
        }
        // One that had most of the time is slow; one that waited for its turn
        // may only be busy.
        if started.elapsed() * 2 >= limit {
            self.mention_limits
                .resting
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(upstream.to_owned(), Instant::now());
            tracing::debug!(
                surface = "dispatch",
                service = "upstream.pool",
                action = "mentions.search",
                upstream,
                "mention search timed out; leaving this server out for a while"
            );
        }
        None
    }

    /// Whether a typed search may contact those of `upstreams` that are not
    /// connected, and take note that it does.
    pub fn mention_warm_up_due(&self, upstreams: &BTreeSet<String>) -> bool {
        let mut warmed = self
            .mention_limits
            .warmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        warmed.retain(|_, since| since.elapsed() < WARM_INTERVAL);
        if warmed.contains_key(upstreams) {
            return false;
        }
        warmed.insert(upstreams.clone(), Instant::now());
        true
    }
}

#[cfg(test)]
#[path = "mention_limits_tests.rs"]
mod tests;
