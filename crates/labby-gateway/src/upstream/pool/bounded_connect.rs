//! The one way to open a shared or subject-scoped upstream connection: bounded
//! by the upstream's discovery limit, and given up at once when that upstream's
//! definition is about to be replaced or removed.
//!
//! Both bounds matter because the caller usually holds the upstream's connect
//! gate, which configuration changes wait for while holding the gateway-wide
//! mutation lease. An upstream that accepts a connection and never answers must
//! not keep either.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use labby_runtime::gateway_config::{UpstreamConfig, UpstreamTransport};

use super::super::types::UpstreamRuntimeOwner;
use super::connect::connect_upstream_with_client;
use super::helpers::{upstream_discovery_timeout, upstream_transport};
use super::{UpstreamConnection, UpstreamPool};

/// Upstreams with a reconcile waiting for their connect gate, with the number
/// of waiting reconciles.
#[derive(Clone, Default)]
pub(super) struct PendingReconciles(Arc<watch::Sender<BTreeMap<String, usize>>>);

impl PendingReconciles {
    /// Make connects of NAMES give up until the returned guard is dropped.
    pub(super) fn begin(&self, names: &HashSet<String>) -> PendingReconcile {
        self.0.send_modify(|pending| {
            for name in names {
                *pending.entry(name.clone()).or_default() += 1;
            }
        });
        PendingReconcile {
            pending: self.clone(),
            names: names.iter().cloned().collect(),
        }
    }

    /// Resolve once a reconcile of UPSTREAM is waiting.
    pub(super) async fn requested(&self, upstream: &str) {
        let mut pending = self.0.subscribe();
        // The sender outlives this borrow of it, so the wait cannot fail.
        drop(
            pending
                .wait_for(|pending| pending.contains_key(upstream))
                .await,
        );
    }
}

pub(super) struct PendingReconcile {
    pending: PendingReconciles,
    names: Vec<String>,
}

impl Drop for PendingReconcile {
    fn drop(&mut self) {
        self.pending.0.send_modify(|pending| {
            for name in &self.names {
                if let Some(waiting) = pending.get_mut(name) {
                    *waiting -= 1;
                    if *waiting == 0 {
                        pending.remove(name);
                    }
                }
            }
        });
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum BoundedConnectError {
    #[error("{0}")]
    Failed(anyhow::Error),
    #[error(
        "timed out after {}s waiting for its {transport} MCP list_tools response",
        .limit.as_secs()
    )]
    TimedOut {
        limit: Duration,
        transport: &'static str,
    },
    #[error("upstream configuration changed while connection was being built")]
    Superseded,
}

impl BoundedConnectError {
    /// The error callers of ATTEMPT see. A failed connect keeps its own error
    /// value, which callers downcast.
    pub(super) fn into_error(self, attempt: &str) -> anyhow::Error {
        match self {
            Self::Failed(error) => error,
            Self::TimedOut { .. } => anyhow::anyhow!("{attempt} {self}"),
            Self::Superseded => anyhow::anyhow!(self),
        }
    }
}

/// A first-polled local connection operation remains unsettled through
/// publication. Dropping a successful but unpublished connection does not
/// establish a clean transport close.
pub(super) struct ConnectReceipt {
    source: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    published: bool,
}

impl ConnectReceipt {
    pub(super) fn pending(pool: &UpstreamPool) -> Self {
        Self {
            source: pool.rolling_source.clone(),
            published: false,
        }
    }

    fn begin(pool: &UpstreamPool, config: &UpstreamConfig, subject: Option<&str>) -> Self {
        let receipt = Self::pending(pool);
        if (config.effective_transport() != Some(UpstreamTransport::Http)
            || config.oauth.is_some()
            || subject.is_some())
            && let Some(source) = &receipt.source
        {
            source.mark_unknown();
        }
        receipt
    }

    pub(super) fn settled(mut self) {
        self.published = true;
    }
}

impl Drop for ConnectReceipt {
    fn drop(&mut self) {
        if !self.published
            && let Some(source) = &self.source
        {
            source.mark_unknown();
        }
    }
}

impl UpstreamPool {
    /// Connect CONFIG and list its tools. Dropping the connect, as a timeout or
    /// a waiting reconcile does here, also reaps a stdio child that was still
    /// starting.
    pub(super) async fn connect_bounded(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
        runtime_owner: Option<&UpstreamRuntimeOwner>,
    ) -> Result<(UpstreamConnection, Vec<rmcp::model::Tool>, ConnectReceipt), BoundedConnectError>
    {
        let limit = upstream_discovery_timeout(config, self.request_timeout);
        let connect = async {
            let receipt = ConnectReceipt::begin(self, config, subject);
            let (connection, tools) = connect_upstream_with_client(
                config,
                subject,
                self.oauth_client_cache.as_ref(),
                self.runtime_origin.as_deref(),
                runtime_owner,
                Some(&self.shared_http_client),
                super::transport_config::HttpTransportBudgets {
                    concurrency: self.call_concurrency,
                    request_timeout: self.request_timeout,
                },
                self.rolling_source.as_deref(),
            )
            .await?;
            Ok((connection, tools, receipt))
        };
        tokio::select! {
            biased;
            () = self.pending_reconciles.requested(&config.name) => {
                Err(BoundedConnectError::Superseded)
            }
            connected = tokio::time::timeout(limit, connect) => match connected {
                Ok(connected) => connected.map_err(BoundedConnectError::Failed),
                Err(_) => Err(BoundedConnectError::TimedOut {
                    limit,
                    transport: upstream_transport(config),
                }),
            },
        }
    }
}

#[cfg(test)]
#[allow(clippy::panic)]
#[path = "bounded_connect_tests.rs"]
mod tests;
