//! Coordinated invalidation of live connections authenticated with upstream OAuth credentials.

use std::collections::HashSet;
use std::sync::Arc;

use futures::FutureExt;

use super::UpstreamPool;

pub(super) type OAuthInvalidationDrain =
    futures::future::Shared<futures::future::BoxFuture<'static, ()>>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OAuthSessionInvalidation {
    pub generic_connections: usize,
    pub subject_connections: usize,
    pub relay_connections: usize,
    pub task_routes: usize,
    pub task_route_storage_failed: bool,
}

impl OAuthSessionInvalidation {
    pub fn ensure_task_routes_durable(self) -> Result<(), String> {
        if self.task_route_storage_failed {
            Err("task route revocation persistence failed".to_string())
        } else {
            Ok(())
        }
    }
    pub fn total(self) -> usize {
        self.generic_connections
            + self.subject_connections
            + self.relay_connections
            + self.task_routes
    }
}

impl UpstreamPool {
    pub(crate) async fn drain_oauth_client_capacity_evictions(&self) {
        let Some(cache) = &self.oauth_client_cache else {
            return;
        };
        loop {
            let drain = {
                let mut owner = self.oauth_invalidation_drain.lock().await;
                if owner.as_ref().is_some_and(|drain| drain.peek().is_some()) {
                    *owner = None;
                }
                if let Some(drain) = owner.as_ref() {
                    drain.clone()
                } else {
                    if !cache.has_pending_invalidations() {
                        return;
                    }
                    // Claim ownership before spawning. Cancellation drops only
                    // this caller's shared wait, never the owned lifecycle work.
                    let pool = self.clone();
                    let cache = cache.clone();
                    let task = tokio::spawn(async move {
                        #[cfg(test)]
                        if let Some(probe) = &pool.oauth_invalidation_drain_probe {
                            probe.started();
                        }
                        let _barrier = Arc::clone(&pool.oauth_invalidation_barrier)
                            .write_owned()
                            .await;
                        while cache.has_pending_invalidations() {
                            for event in cache.take_pending_invalidations() {
                                if !event.is_current() {
                                    continue;
                                }
                                if let Some(subject) = event.subject {
                                    pool.invalidate_oauth_subject_sessions_guarded(
                                        &event.upstream,
                                        &subject,
                                        "oauth.client_cache.invalidate",
                                    )
                                    .await;
                                } else {
                                    pool.invalidate_oauth_upstream_sessions_guarded(
                                        &[event.upstream],
                                        "oauth.refresh.rejected",
                                    )
                                    .await;
                                }
                            }
                        }
                        #[cfg(test)]
                        if let Some(probe) = &pool.oauth_invalidation_drain_probe {
                            probe.finishing().await;
                        }
                    });
                    let drain = async move {
                        if let Err(error) = task.await {
                            tracing::warn!(error = %error, "OAuth lifecycle invalidation task failed");
                        }
                    }
                    .boxed()
                    .shared();
                    *owner = Some(drain.clone());
                    drain
                }
            };
            drain.await;
            // Recheck the queue after completion: an event may have arrived
            // after the worker's final snapshot while this caller was waiting.
        }
    }

    pub async fn invalidate_oauth_subject_sessions(
        &self,
        upstream: &str,
        subject: &str,
        reason: &'static str,
    ) -> OAuthSessionInvalidation {
        let _barrier = self.oauth_invalidation_barrier.write().await;
        self.invalidate_oauth_subject_sessions_guarded(upstream, subject, reason)
            .await
    }

    pub(crate) async fn invalidate_oauth_subject_sessions_guarded(
        &self,
        upstream: &str,
        subject: &str,
        reason: &'static str,
    ) -> OAuthSessionInvalidation {
        if let Some(cache) = &self.oauth_client_cache {
            cache.advance_subject_epoch(upstream, subject);
            cache.evict_subject(upstream, subject);
        }
        let subject_connection = self
            .subject_connections
            .write()
            .await
            .remove(&(upstream.to_string(), subject.to_string()));
        self.subject_connect_errors
            .write()
            .await
            .remove(&(upstream.to_owned(), subject.to_owned()));
        self.forget_relay_failure(upstream, subject);
        self.subject_extensions.forget(upstream, subject);
        let generic_connection = {
            let matches = self
                .generic_oauth_subjects
                .read()
                .await
                .get(upstream)
                .is_some_and(|cached| cached == subject);
            if matches {
                self.generic_oauth_subjects.write().await.remove(upstream);
                self.remove_connection_binding(upstream).await
            } else {
                None
            }
        };
        let relay_connections = {
            let mut cache = self.relay_connections.write().await;
            let keys = cache
                .keys()
                .filter(|(name, _, cached_subject, _)| {
                    name == upstream && cached_subject.as_deref() == Some(subject)
                })
                .cloned()
                .collect::<Vec<_>>();
            keys.into_iter()
                .filter_map(|key| cache.remove(&key).map(|entry| (key.0, entry)))
                .collect::<Vec<_>>()
        };
        let task_routes = self
            .invalidate_task_routes_for_oauth_subject(upstream, subject, reason)
            .await;
        if let Err(error) = &task_routes {
            tracing::error!(action = "task.routes.revoke", error = %error, "durable task revocation failed");
            self.close_task_companions(reason).await;
        }
        self.invalidate_skills_for_subject(upstream, Some(subject))
            .await;
        let counts = OAuthSessionInvalidation {
            generic_connections: usize::from(generic_connection.is_some()),
            subject_connections: usize::from(subject_connection.is_some()),
            relay_connections: relay_connections.len(),
            task_routes: task_routes.as_ref().copied().unwrap_or(0),
            task_route_storage_failed: task_routes.is_err(),
        };
        let subject_upstream = upstream.to_string();
        let subject_shutdown = async move {
            if let Some(connection) = subject_connection {
                connection
                    ._connection
                    .shutdown(&subject_upstream, reason)
                    .await;
            }
        };
        let generic_upstream = upstream.to_string();
        let generic_shutdown = async move {
            if let Some(connection) = generic_connection {
                connection.shutdown(&generic_upstream, reason).await;
            }
        };
        let relay_shutdown = futures::future::join_all(relay_connections.into_iter().map(
            |(name, connection)| async move {
                connection._connection.shutdown(&name, reason).await;
            },
        ));
        // Peer shutdown can perform transport I/O. Keep it outside the global
        // credential writer span: all publication-capable cache entries have
        // already been detached above, so shutdown is cleanup, not fencing.
        let shutdown_barrier = Arc::clone(&self.oauth_invalidation_barrier);
        tokio::spawn(async move {
            let after_writer = shutdown_barrier.read().await;
            drop(after_writer);
            tokio::join!(generic_shutdown, subject_shutdown, relay_shutdown);
        });
        counts
    }

    /// Close live peers only for upstreams backed by the shared Google credential.
    pub async fn invalidate_oauth_upstream_sessions(
        &self,
        upstreams: &[String],
        reason: &'static str,
    ) -> OAuthSessionInvalidation {
        let _barrier = self.oauth_invalidation_barrier.write().await;
        self.invalidate_oauth_upstream_sessions_guarded(upstreams, reason)
            .await
    }

    pub(crate) async fn invalidate_oauth_upstream_sessions_guarded(
        &self,
        upstreams: &[String],
        reason: &'static str,
    ) -> OAuthSessionInvalidation {
        let upstreams = upstreams.iter().map(String::as_str).collect::<HashSet<_>>();
        if let Some(cache) = &self.oauth_client_cache {
            for upstream in &upstreams {
                cache.advance_upstream_epoch(upstream);
                cache.evict_upstream(upstream);
            }
        }
        for upstream in &upstreams {
            self.subject_extensions.forget_upstream(upstream);
        }
        let subject_connections = {
            let mut cache = self.subject_connections.write().await;
            let keys = cache
                .keys()
                .filter(|(name, _)| upstreams.contains(name.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            keys.into_iter()
                .filter_map(|key| cache.remove(&key).map(|entry| (key.0, entry)))
                .collect::<Vec<_>>()
        };
        let generic_connections = {
            let names = self
                .generic_oauth_subjects
                .read()
                .await
                .keys()
                .filter(|name| upstreams.contains(name.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            let mut removed = Vec::new();
            for name in names {
                self.generic_oauth_subjects.write().await.remove(&name);
                if let Some(connection) = self.remove_connection_binding(&name).await {
                    removed.push((name, connection));
                }
            }
            removed
        };
        let relay_connections = {
            let mut cache = self.relay_connections.write().await;
            let keys = cache
                .keys()
                .filter(|(name, _, subject, _)| {
                    subject.is_some() && upstreams.contains(name.as_str())
                })
                .cloned()
                .collect::<Vec<_>>();
            keys.into_iter()
                .filter_map(|key| cache.remove(&key).map(|entry| (key.0, entry)))
                .collect::<Vec<_>>()
        };
        let task_routes = self
            .invalidate_oauth_task_routes_for_upstreams(&upstreams, reason)
            .await;
        if let Err(error) = &task_routes {
            tracing::error!(action = "task.routes.revoke", error = %error, "durable task revocation failed");
            self.close_task_companions(reason).await;
        }
        for name in &upstreams {
            self.invalidate_upstream_skills(name).await;
        }
        let counts = OAuthSessionInvalidation {
            generic_connections: generic_connections.len(),
            subject_connections: subject_connections.len(),
            relay_connections: relay_connections.len(),
            task_routes: task_routes.as_ref().copied().unwrap_or(0),
            task_route_storage_failed: task_routes.is_err(),
        };
        let subject_shutdown = futures::future::join_all(subject_connections.into_iter().map(
            |(name, connection)| async move {
                connection._connection.shutdown(&name, reason).await;
            },
        ));
        let generic_shutdown = futures::future::join_all(
            generic_connections
                .into_iter()
                .map(|(name, connection)| async move { connection.shutdown(&name, reason).await }),
        );
        let relay_shutdown = futures::future::join_all(relay_connections.into_iter().map(
            |(name, connection)| async move {
                connection._connection.shutdown(&name, reason).await;
            },
        ));
        // See the subject-scoped path above: detach under the lifecycle writer,
        // then let transport shutdown proceed after the caller releases it.
        let shutdown_barrier = Arc::clone(&self.oauth_invalidation_barrier);
        tokio::spawn(async move {
            let after_writer = shutdown_barrier.read().await;
            drop(after_writer);
            tokio::join!(generic_shutdown, subject_shutdown, relay_shutdown);
        });
        counts
    }
}

#[cfg(test)]
#[path = "oauth_invalidation_tests.rs"]
pub(super) mod rejection_tests;
