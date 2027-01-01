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
use rmcp::ErrorData;
use rmcp::model::{ClientCapabilities, CustomNotification, SubscriptionFilter};
use rmcp::service::{SubscriptionContext, SubscriptionSink};

use labby_gateway::upstream::pool::UpstreamPool;
use labby_gateway::upstream::pool::extension_subjects::{
    ExtensionListener, ExtensionNotices, passthrough_listen_fields,
};
use labby_gateway::upstream::pool::extensions::{
    UpstreamExtensionDeclaration, attribute_notification, client_declares_notification,
    passthrough_keys,
};

use crate::config::UpstreamConfig;
use crate::mcp::context::{
    auth_context_from_extensions, tool_execute_scope_allowed, upstream_uses_capability_relay,
};
use crate::mcp::extension_proxy::LEARN_CONCURRENCY;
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
        let pool = manager.current_pool_sync();
        let declared = pool.as_ref().is_some_and(|pool| {
            pool.passes_extensions_on(|name| self.route_scope.allows_upstream(name))
        });
        // One that is not connected, such as right after a start, may declare
        // any. So may one that each person signs in to.
        let unknown = || {
            manager.upstream_config_snapshot().is_none_or(|configs| {
                configs.iter().any(|config| {
                    config.enabled
                        && self.route_scope.allows_upstream(&config.name)
                        && (config.oauth.is_some()
                            || pool
                                .as_ref()
                                .is_none_or(|pool| !pool.is_connected_now(&config.name)))
                })
            })
        };
        if declared || unknown() {
            fields
        } else {
            BTreeSet::new()
        }
    }

    /// Pass on the extension notices that CONTEXT's client listens for. Returns
    /// when the stream has to end because of the listener's own sign-in, see
    /// [`Self::sign_in_ends`].
    ///
    /// Call it on the server itself, not on the caller's view of it: which
    /// servers the caller may see is read again while the client listens.
    pub(crate) async fn relay_extension_notices(
        &self,
        context: &SubscriptionContext,
    ) -> Result<(), ErrorData> {
        let fields = passthrough_listen_fields(&context.accepted().extensions);
        let capabilities = listener_capabilities(context);
        if fields.is_empty() || passthrough_keys(&capabilities).next().is_none() {
            return std::future::pending().await;
        }
        let sign_in = self.sign_in_ends(context.request_context());
        tokio::pin!(sign_in);
        let (found, mut finds) = tokio::sync::mpsc::channel(1);
        let look = self.look_for_upstreams(context, &capabilities, found);
        tokio::pin!(look);
        let mut streams = FuturesUnordered::new();
        let mut heard = HashSet::new();
        // Each branch only takes what is ready, so that no server, however slow
        // to connect, holds up what another one sends.
        loop {
            tokio::select! {
                ended = &mut sign_in => return ended,
                () = &mut look => {}
                Some((pool, upstream)) = finds.recv() => {
                    if heard.insert(upstream.clone()) {
                        streams.push(self.hear_upstream(
                            pool,
                            upstream,
                            context,
                            &fields,
                            &capabilities,
                        ));
                    }
                }
                Some(upstream) = streams.next(), if !streams.is_empty() => {
                    heard.remove(&upstream);
                }
            }
        }
    }

    /// Send FOUND each server that declared an extension this client declared
    /// too, again at every check. Those that are known come first, then the
    /// person's others, each as soon as it has said what it offers.
    async fn look_for_upstreams(
        &self,
        context: &SubscriptionContext,
        capabilities: &ClientCapabilities,
        found: tokio::sync::mpsc::Sender<(Arc<UpstreamPool>, String)>,
    ) {
        let request = context.request_context();
        let wanted = passthrough_keys(capabilities).collect::<HashSet<_>>();
        let wants = |declaration: &UpstreamExtensionDeclaration| {
            declaration
                .extensions
                .keys()
                .chain(declaration.experimental.keys())
                .any(|key| wanted.contains(key.as_str()))
        };
        let mut recheck = tokio::time::interval(RECHECK);
        recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            recheck.tick().await;
            let Some(pool) = self.current_upstream_pool().await else {
                continue;
            };
            let view = self.for_caller(&request.extensions).await;
            let (declarations, unknown) = view.caller_extension_declarations(&pool, request).await;
            for declaration in declarations.into_iter().filter(&wants) {
                let find = (Arc::clone(&pool), declaration.upstream);
                found.send(find).await.ok();
            }
            let Some(subject) = self.extension_subject(request) else {
                continue;
            };
            let connects = unknown
                .iter()
                .map(|config| pool.learn_subject_extensions(config, &subject))
                .collect::<Vec<_>>();
            let mut learned = futures::stream::iter(connects).buffer_unordered(LEARN_CONCURRENCY);
            while let Some(declaration) = learned.next().await {
                if let Some(declaration) = declaration.filter(wants) {
                    let find = (Arc::clone(&pool), declaration.upstream);
                    found.send(find).await.ok();
                }
            }
        }
    }

    /// Hear one server until the person may no longer hear it or something
    /// about it changed, and return its name.
    async fn hear_upstream(
        &self,
        pool: Arc<UpstreamPool>,
        upstream: String,
        context: &SubscriptionContext,
        fields: &BTreeSet<String>,
        capabilities: &ClientCapabilities,
    ) -> String {
        let Some(manager) = &self.gateway_manager else {
            return upstream;
        };
        let Some(config) = manager.upstream_config(&upstream).await else {
            return upstream;
        };
        let subject = if config.oauth.is_some() {
            let Some(subject) = self.extension_subject(context.request_context()) else {
                return upstream;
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
            subject: subject.as_deref(),
            extensions: &context.request_context().extensions,
            capabilities,
            sink: context.sink(),
        };
        let session = StreamSession {
            pool: Arc::clone(&pool),
            id: crate::mcp::server::next_relay_session_id(),
        };
        pool.relay_extension_notices(
            ExtensionListener {
                config: &config,
                person: self
                    .request_subject(context.request_context())
                    .unwrap_or_default(),
                subject: subject.as_deref(),
                fields,
                capabilities,
                downstream: &peer,
                session_id: session.id,
                own_connection: upstream_uses_capability_relay(&config),
            },
            &notices,
        )
        .await;
        upstream
    }
}

/// What the client of a listen stream declared, nothing if it may not execute.
/// An extension's requests need that right, as nothing says what they do, and
/// its notices are no more open than they are.
pub(crate) fn listener_capabilities(context: &SubscriptionContext) -> ClientCapabilities {
    let request = context.request_context();
    if !tool_execute_scope_allowed(auth_context_from_extensions(&request.extensions)) {
        return ClientCapabilities::default();
    }
    request.client_capabilities().unwrap_or_default()
}

/// The relay session of one stream. Each has its own, as the connections of one
/// session are limited, and it ends with the stream however that ends.
struct StreamSession {
    pool: Arc<UpstreamPool>,
    id: u64,
}

impl Drop for StreamSession {
    fn drop(&mut self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (pool, id) = (Arc::clone(&self.pool), self.id);
        runtime.spawn(async move { pool.finish_stateless_relay_session(id).await });
    }
}

/// One listening client toward one server.
struct ListenerNotices<'a> {
    server: &'a LabMcpServer,
    pool: &'a Arc<UpstreamPool>,
    config: &'a UpstreamConfig,
    subject: Option<&'a str>,
    extensions: &'a rmcp::model::Extensions,
    capabilities: &'a ClientCapabilities,
    sink: &'a SubscriptionSink,
}

impl ExtensionNotices for ListenerNotices<'_> {
    // Rights, sign-ins, settings and connections change while a client listens.
    async fn current(&self) -> bool {
        let name = &self.config.name;
        self.server
            .current_upstream_pool()
            .await
            .is_some_and(|now| Arc::ptr_eq(&now, self.pool))
            && self.pool.upstream_config_matches(self.config)
            && self
                .subject
                .is_none_or(|subject| self.pool.knows_subject_extensions(name, subject))
            && self
                .server
                .for_caller(self.extensions)
                .await
                .route_scope
                .allows_upstream(name)
            && self.server.route_team_credential_valid(name).await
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
pub(crate) mod tests;
