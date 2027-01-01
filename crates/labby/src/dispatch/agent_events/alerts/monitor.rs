//! Watches servers and sign-ins, and announces what changed.
//!
//! One pass every 30 seconds reads what the gateway already knows. Changes of
//! the same kind in one pass make one alert, so an outage that takes many
//! servers down does not send one each.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use labby_gateway::gateway::manager::GatewayManager;
use labby_gateway::upstream::pool::{ServerHealth, UpstreamPool};
use labby_runtime::gateway_config::UpstreamConfig;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::super::AgentEvents;
use super::tracker::{Change, Moment, ServerKey, Tracker};
use super::{AboutServer, AlertKind, now_ms, when};

const PASS: Duration = Duration::from_secs(30);
/// How often a server without a probe task is asked whether it answers: while
/// that is in doubt, and while it is not. A server with per-person sign-in is
/// asked only in doubt, and less often once its outage was announced. Both are
/// a little shorter than whole passes, so that a pass that is early counts.
const RECHECK_DOUBTED: Duration = Duration::from_secs(25);
const RECHECK_SHARED: Duration = Duration::from_secs(55);
const RECHECK_KNOWN: Duration = Duration::from_mins(5);
/// Longer than a connect may take.
const RECHECK_LIMIT: Duration = Duration::from_mins(2);
const RECHECKS_AT_ONCE: usize = 16;
/// So that one server that never answers leaves room for the others.
const RECHECKS_AT_ONCE_PER_SERVER: usize = 2;
/// What the last pass may still take to deliver when Labby stops.
const FINISH_LIMIT: Duration = Duration::from_secs(5);

/// What was announced and has not been taken back, kept across restarts.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
struct Announced {
    down: Vec<(ServerKey, i64)>,
    expired_sign_ins: Vec<ServerKey>,
}

impl Announced {
    fn load(path: &std::path::Path) -> Self {
        match crate::installation::secure_file::read_private(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(
                        subsystem = "agent_events",
                        error = %error,
                        "what was announced before the restart cannot be read; it may be announced again"
                    );
                }
                Self::default()
            }
        }
    }

    fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        crate::installation::secure_file::replace_journal(path, &bytes)
    }
}

pub(super) struct Monitor {
    events: Arc<AgentEvents>,
    manager: Arc<GatewayManager>,
    path: PathBuf,
    tracker: Tracker,
    saved: Announced,
    /// When each server was last asked again, and whom is being asked now.
    rechecked: HashMap<ServerKey, tokio::time::Instant>,
    asking: HashSet<ServerKey>,
    rechecks: tokio::task::JoinSet<ServerKey>,
    slots: Arc<tokio::sync::Semaphore>,
    started: tokio::time::Instant,
}

impl Monitor {
    pub(super) async fn new(
        events: Arc<AgentEvents>,
        manager: Arc<GatewayManager>,
        path: PathBuf,
    ) -> Self {
        let from = path.clone();
        let saved = tokio::task::spawn_blocking(move || Announced::load(&from))
            .await
            .unwrap_or_default();
        if let Some(cache) = manager.oauth_client_cache() {
            cache
                .expired_sign_ins()
                .restore_announced(saved.expired_sign_ins.iter().cloned());
        }
        Self {
            events,
            manager,
            path,
            tracker: Tracker::restored(saved.down.iter().cloned()),
            saved,
            rechecked: HashMap::new(),
            asking: HashSet::new(),
            rechecks: tokio::task::JoinSet::new(),
            slots: Arc::new(tokio::sync::Semaphore::new(RECHECKS_AT_ONCE)),
            started: tokio::time::Instant::now(),
        }
    }

    pub(super) async fn pass(&mut self) {
        let configs = self.manager.upstream_configs().await;
        let enabled: HashSet<&str> = configs
            .iter()
            .filter(|config| config.enabled)
            .map(|config| config.name.as_str())
            .collect();
        self.tracker.keep(|server| enabled.contains(server));
        self.rechecked
            .retain(|(server, _), _| enabled.contains(server.as_str()));

        let (mut down, mut up) = (Vec::new(), Vec::new());
        if let Some(pool) = self.manager.current_pool().await {
            let now = Moment {
                mono: i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX),
                wall: now_ms(),
            };
            let observed: HashMap<ServerKey, (ServerHealth, Duration)> = pool
                .server_health(&configs)
                .await
                .into_iter()
                .map(|seen| ((seen.server, seen.subject), (seen.health, seen.age)))
                .collect();
            self.tracker.tidy(|key| observed.contains_key(key), now);
            let mut keys: Vec<&ServerKey> = observed.keys().collect();
            keys.sort();
            for key in keys {
                let (health, age) = observed[key];
                let (list, fields) = match self.tracker.observe(key, health, age, now) {
                    Some(Change::Down { reason, since }) => {
                        (&mut down, json!({"reason": reason, "since": when(since)}))
                    }
                    Some(Change::Up { down_since }) => {
                        (&mut up, json!({"down_since": when(down_since)}))
                    }
                    None => continue,
                };
                let (server, subject) = key.clone();
                list.push(AboutServer {
                    server,
                    subject,
                    fields,
                });
            }
            // Nobody is asked anything when nobody waits for the answer.
            if self.events.alerts.servers_followed() {
                self.recheck(&pool, &configs);
            }
        }
        let expired = self
            .manager
            .oauth_client_cache()
            .map_or_else(Vec::new, |cache| {
                let sign_ins = cache.expired_sign_ins();
                sign_ins.keep(|server| enabled.contains(server));
                sign_ins
                    .take_new()
                    .into_iter()
                    .map(|(server, subject)| AboutServer {
                        server,
                        subject,
                        fields: json!({}),
                    })
                    .collect()
            });
        // Written first: after a crash in between, silence is better than the
        // same alert again on every restart.
        self.save().await;
        for (kind, servers) in [
            (AlertKind::ServerDown, down),
            (AlertKind::ServerUp, up),
            (AlertKind::SignInExpired, expired),
        ] {
            if !servers.is_empty() {
                tracing::info!(
                    subsystem = "agent_events",
                    event = kind.name(),
                    servers = servers.len(),
                    "announcing a change in Labby's servers"
                );
            }
            self.events.announce_servers(kind, servers).await;
        }
    }

    /// Ask servers whether they answer, where nothing else does. One with
    /// per-person sign-in is asked with the sign-in of the person whose call
    /// failed, until it answers. No pass waits: the next sees the outcome.
    fn recheck(&mut self, pool: &Arc<UpstreamPool>, configs: &[UpstreamConfig]) {
        while let Some(done) = self.rechecks.try_join_next() {
            match done {
                Ok(key) => drop(self.asking.remove(&key)),
                // Which one it was is not known, so let all be asked again.
                Err(_) => self.asking.clear(),
            }
        }
        let now = tokio::time::Instant::now();
        let mut doubted: HashSet<ServerKey> = self.tracker.in_doubt().into_iter().collect();
        let relayed = pool.subjects_in_doubt().into_iter();
        doubted.extend(relayed.map(|(server, subject)| (server, Some(subject))));
        let shared = configs
            .iter()
            .filter(|config| config.enabled && config.oauth.is_none())
            .map(|config| (config.name.clone(), None));
        let mut keys: Vec<ServerKey> = doubted
            .iter()
            .filter(|(_, subject)| subject.is_some())
            .cloned()
            .chain(shared)
            .collect();
        self.rechecked.retain(|key, _| keys.contains(key));
        // Whoever waited longest goes first.
        keys.sort_by_cached_key(|key| (self.rechecked.get(key).copied(), key.clone()));
        for key in keys {
            let known = self.tracker.still_down(&key);
            let pause = match &key.1 {
                Some(_) if known => RECHECK_KNOWN,
                None if known || !doubted.contains(&key) => RECHECK_SHARED,
                _ => RECHECK_DOUBTED,
            };
            let waited = self
                .rechecked
                .get(&key)
                .is_none_or(|last| now.duration_since(*last) >= pause);
            let for_server = self
                .asking
                .iter()
                .filter(|(name, _)| *name == key.0)
                .count();
            let Some(config) = configs.iter().find(|config| config.name == key.0) else {
                continue;
            };
            if !waited
                || for_server >= RECHECKS_AT_ONCE_PER_SERVER
                || !self.asking.insert(key.clone())
            {
                continue;
            }
            self.rechecked.insert(key.clone(), now);
            let (pool, config) = (Arc::clone(pool), config.clone());
            let slots = Arc::clone(&self.slots);
            self.rechecks.spawn(async move {
                let _slot = slots.acquire_owned().await;
                let asked = async {
                    match &key.1 {
                        Some(subject) => pool.recheck_subject(&config, subject, known).await,
                        None => pool.recheck_shared(&config, known).await,
                    }
                };
                drop(tokio::time::timeout(RECHECK_LIMIT, asked).await);
                key
            });
        }
    }

    async fn save(&mut self) {
        let announced = Announced {
            down: self.tracker.announced_down(),
            expired_sign_ins: self
                .manager
                .oauth_client_cache()
                .map_or_else(Vec::new, |cache| cache.expired_sign_ins().announced()),
        };
        if announced == self.saved {
            return;
        }
        let path = self.path.clone();
        let saved =
            tokio::task::spawn_blocking(move || announced.save(&path).map(|()| announced)).await;
        match saved {
            Ok(Ok(announced)) => self.saved = announced,
            Ok(Err(error)) => tracing::warn!(
                subsystem = "agent_events",
                error = %error,
                "what was announced cannot be written down; a restart may announce it again"
            ),
            Err(error) => tracing::warn!(
                subsystem = "agent_events",
                error = %error,
                "writing down what was announced failed"
            ),
        }
    }
}

impl AgentEvents {
    /// Announce changes of the gateway's servers and sign-ins until cancelled.
    pub(crate) async fn watch_gateway(
        self: Arc<Self>,
        manager: Arc<GatewayManager>,
        cancel: CancellationToken,
    ) {
        let path = crate::installation::InstallationPaths::resolve()
            .map(|paths| paths.root().join("agent-notifications").join("alerts.json"));
        let Ok(path) = path else {
            tracing::warn!(
                subsystem = "agent_events",
                "alerts about servers are off: no installation folder"
            );
            return;
        };
        let mut monitor = Monitor::new(self, manager, path).await;
        let mut passes = tokio::time::interval(PASS);
        passes.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                _ = passes.tick() => {}
            }
            let mut pass = std::pin::pin!(monitor.pass());
            tokio::select! {
                () = &mut pass => {}
                // What is written down as announced should also be delivered.
                () = cancel.cancelled() => {
                    drop(tokio::time::timeout(FINISH_LIMIT, pass).await);
                    return;
                }
            }
        }
    }
}

#[cfg(all(test, feature = "proxy-testkit"))]
mod tests;
