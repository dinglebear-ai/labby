//! Notices of extensions Labby doesn't know, for clients on MCP 2026-07-28.
//!
//! Such a client hears only what it asked for with `subscriptions/listen`, and
//! an extension asks with a filter field of its own. Labby can't tell what a
//! field means, so it passes the field on: for as long as the client listens,
//! each connected server that declared one of the client's extensions gets a
//! stream with those fields, opened with the sign-in of the listening person.
//! A server on an older version has no such stream. What it pushes on the
//! shared connection goes through
//! [`notify_extension_peers`](super::extension_proxy::notify_extension_peers).

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use rmcp::model::{ClientCapabilities, CustomNotification, SubscriptionFilter};
use rmcp::service::{SubscriptionContext, SubscriptionSink};

use labby_gateway::upstream::pool::UpstreamPool;
use labby_gateway::upstream::pool::extension_subjects::{
    ExtensionListener, ExtensionNotices, passthrough_listen_fields,
};
use labby_gateway::upstream::pool::extensions::{
    attribute_notification, client_declares_notification, passthrough_keys,
};

use crate::config::UpstreamConfig;
use crate::mcp::context::upstream_uses_capability_relay;
use crate::mcp::server::LabMcpServer;

/// How often a listening client's servers are looked at again, so that one
/// connected, changed or replaced since is heard too.
const RECHECK: Duration = Duration::from_secs(30);

impl LabMcpServer {
    /// Fields of a listen filter that Labby accepts for connected servers.
    ///
    /// The SDK confirms the filter before Labby learns who is asking, so this
    /// means "passed on", not "a server will send it". It says only whether
    /// some server on the route could know the field.
    pub(crate) fn accepted_extension_fields(
        &self,
        requested: &SubscriptionFilter,
    ) -> BTreeSet<String> {
        let fields = passthrough_listen_fields(&requested.extensions);
        if fields.is_empty() || !self.route_scope.exposes_tools() {
            return BTreeSet::new();
        }
        let Some(manager) = &self.gateway_manager else {
            return BTreeSet::new();
        };
        let signs_in = || {
            manager.upstream_config_snapshot().is_none_or(|configs| {
                configs.iter().any(|config| {
                    config.enabled
                        && config.oauth.is_some()
                        && self.route_scope.allows_upstream(&config.name)
                })
            })
        };
        let declared = manager.current_pool_sync().is_some_and(|pool| {
            pool.passes_extensions_on(|name| self.route_scope.allows_upstream(name))
        });
        if declared || signs_in() {
            fields
        } else {
            BTreeSet::new()
        }
    }

    /// Pass on the extension notices that CONTEXT's client listens for. Runs
    /// until dropped.
    pub(crate) async fn relay_extension_notices(&self, context: &SubscriptionContext) {
        let fields = passthrough_listen_fields(&context.accepted().extensions);
        let capabilities = context
            .request_context()
            .client_capabilities()
            .unwrap_or_default();
        if fields.is_empty() || passthrough_keys(&capabilities).next().is_none() {
            std::future::pending::<()>().await;
        }
        let mut streams = FuturesUnordered::new();
        let mut heard = HashSet::new();
        let mut recheck = tokio::time::interval(RECHECK);
        recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = recheck.tick() => {
                    let Some(pool) = self.current_upstream_pool().await else { continue };
                    for upstream in self.upstreams_to_hear(&pool, context, &capabilities).await {
                        if heard.insert(upstream.clone()) {
                            streams.push(self.hear_upstream(
                                Arc::clone(&pool),
                                upstream,
                                context,
                                &fields,
                                &capabilities,
                            ));
                        }
                    }
                }
                Some((upstream, again)) = streams.next(), if !streams.is_empty() => {
                    if again {
                        heard.remove(&upstream);
                    }
                }
            }
        }
    }

    /// The servers that declared an extension this client declared too.
    async fn upstreams_to_hear(
        &self,
        pool: &UpstreamPool,
        context: &SubscriptionContext,
        capabilities: &ClientCapabilities,
    ) -> Vec<String> {
        let wanted = passthrough_keys(capabilities).collect::<HashSet<_>>();
        self.extension_declarations_for_listen(pool, context.request_context())
            .await
            .into_iter()
            .filter(|declaration| {
                declaration
                    .extensions
                    .keys()
                    .chain(declaration.experimental.keys())
                    .any(|key| wanted.contains(key.as_str()))
            })
            .map(|declaration| declaration.upstream)
            .collect()
    }

    /// Hear one server until it can't serve the stream or the person may no
    /// longer hear it. Returns whether to look at it again at the next check.
    async fn hear_upstream(
        &self,
        pool: Arc<UpstreamPool>,
        upstream: String,
        context: &SubscriptionContext,
        fields: &BTreeSet<String>,
        capabilities: &ClientCapabilities,
    ) -> (String, bool) {
        let Some(manager) = &self.gateway_manager else {
            return (upstream, false);
        };
        let Some(config) = manager.upstream_config(&upstream).await else {
            return (upstream, true);
        };
        let subject = if config.oauth.is_some() {
            let Some(subject) = self.extension_subject(context.request_context()) else {
                return (upstream, false);
            };
            Some(subject)
        } else {
            None
        };
        let peer = context.request_context().peer.clone();
        let notices = ListenerNotices {
            server: self,
            pool: &pool,
            config: &config,
            capabilities,
            sink: context.sink(),
        };
        pool.relay_extension_notices(
            ExtensionListener {
                config: &config,
                subject: subject.as_deref(),
                fields,
                capabilities,
                downstream: &peer,
                session_id: self.relay_session_id,
                own_connection: upstream_uses_capability_relay(&config),
            },
            &notices,
        )
        .await;
        let again = !notices.current().await;
        (upstream, again)
    }
}

/// One listening client toward one server.
struct ListenerNotices<'a> {
    server: &'a LabMcpServer,
    pool: &'a Arc<UpstreamPool>,
    config: &'a UpstreamConfig,
    capabilities: &'a ClientCapabilities,
    sink: &'a SubscriptionSink,
}

impl ExtensionNotices for ListenerNotices<'_> {
    // Rights, settings and connections change while a client listens.
    async fn current(&self) -> bool {
        self.server
            .current_upstream_pool()
            .await
            .is_some_and(|now| Arc::ptr_eq(&now, self.pool))
            && self.pool.upstream_config_matches(self.config)
            && self
                .server
                .route_team_credential_valid(&self.config.name)
                .await
    }

    async fn deliver(&self, field: &str, mut notification: CustomNotification) -> bool {
        if !client_declares_notification(self.capabilities, &notification.method) {
            return true;
        }
        attribute_notification(&mut notification, &self.config.name);
        self.sink.send_extension(field, notification).await.is_ok()
    }
}

#[cfg(test)]
#[path = "extension_notices_tests.rs"]
mod tests;
