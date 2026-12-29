//! What is behind each linked Labby, kept per upstream and caller.
//!
//! The wire format is `linked_wire.rs`; who may see a row, and under which
//! name, is decided by the gateway manager (`gateway/manager/linked.rs`).
//!
//! # Freshness without stalls
//!
//! A list a run can still use is served at once and refreshed behind it. Only a
//! first fetch is waited for, and only as long as the caller says, so a linked
//! Labby that is slow or gone costs a run a bounded wait and never the run. A
//! failed refresh keeps the last list for naming (a call can then say which
//! Labby is unreachable) but reports the failure, and discovery leaves the rows
//! out until a refresh works again.
//!
//! Lists are kept per OAuth subject: each is what the linked Labby shows that
//! one identity.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use labby_codemode::snippet::store::SnippetInputSpec;
use labby_runtime::gateway_config::UpstreamConfig;
use rmcp::RoleClient;
use rmcp::model::Tool;
use rmcp::service::Peer;
use tokio::sync::Mutex;

use super::super::types::UpstreamTool;
use super::UpstreamPool;
use super::helpers::DISCOVERY_TIMEOUT;
use super::linked_wire::LINKED_EXTENSION_KEY;

mod fetch;
use fetch::Fetched;

/// How long a complete list is used before it is asked for again.
const FRESH: Duration = Duration::from_secs(30);
/// The same for a list that the linked Labby said was still being built.
const PARTIAL_FRESH: Duration = Duration::from_secs(2);
/// Oldest list served while its refresh runs behind it.
const STALE_LIMIT: Duration = Duration::from_mins(10);
/// Wait after a failed fetch before the next one.
const RETRY_AFTER: Duration = Duration::from_secs(5);
/// A list this young is not asked for again, even for a name it lacks.
const REASK: Duration = Duration::from_secs(2);
/// Drop a list nobody asked for in this long.
const IDLE: Duration = Duration::from_mins(30);
const MAX_LISTS: usize = 256;
const MAX_PAGES: usize = 64;
/// Most rows taken from one linked Labby. Higher than one server's
/// `MAX_UPSTREAM_TOOLS`: this is everything behind it.
const MAX_LINKED_ENTRIES: usize = 5_000;

/// One tool behind a linked Labby.
#[derive(Debug, Clone)]
pub(crate) struct LinkedTool {
    /// The descriptor under the name the linked Labby takes it by,
    /// `<namespace>::<tool>`, with the link as its upstream.
    pub(crate) tool: UpstreamTool,
    /// Instance ids of the Labbys a call goes through, nearest first.
    pub(crate) path: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct LinkedSnippet {
    pub(crate) description: Option<String>,
    pub(crate) tags: Vec<String>,
    pub(crate) inputs: BTreeMap<String, SnippetInputSpec>,
    pub(crate) path: Vec<String>,
}

/// Everything one linked Labby shows one caller.
#[derive(Debug, Clone, Default)]
pub(crate) struct LinkedCatalog {
    revision: String,
    /// The linked Labby was still building its list.
    pub(crate) partial: bool,
    pub(crate) max_programmatic_response_bytes: u64,
    /// Tools by the linked Labby's namespace, then by tool name.
    pub(crate) namespaces: BTreeMap<String, BTreeMap<String, LinkedTool>>,
    pub(crate) snippets: BTreeMap<String, LinkedSnippet>,
}

/// How far a lookup goes to get a list.
#[derive(Debug, Clone, Copy)]
pub(crate) enum LinkedLookup {
    /// Use an open connection, and wait this long for a first list.
    Connected(Duration),
    /// Also open the connection.
    Connect(Duration),
    /// Ask again even if the list looks current.
    Refresh(Duration),
}

impl LinkedLookup {
    const fn wait(self) -> Duration {
        match self {
            Self::Connected(wait) | Self::Connect(wait) | Self::Refresh(wait) => wait,
        }
    }

    const fn connects(self) -> bool {
        !matches!(self, Self::Connected(_))
    }
}

/// What is known about one linked Labby after a lookup.
#[derive(Debug, Clone, Default)]
pub(crate) struct LinkedState {
    pub(crate) catalog: Option<Arc<LinkedCatalog>>,
    /// The connection to it is open.
    pub(crate) connected: bool,
    /// The server is a Labby that lists what is behind it.
    pub(crate) labby: bool,
    /// A fetch is still running.
    pub(crate) pending: bool,
    /// Why the last fetch failed, while that still holds.
    pub(crate) failure: Option<String>,
}

/// Upstream, configuration fingerprint, OAuth subject. The fingerprint makes a
/// changed address or exposure a different list.
type LinkedKey = (String, String, Option<String>);

struct CachedCatalog {
    catalog: Option<Arc<LinkedCatalog>>,
    /// When the last fetch that worked ended, and the last one at all.
    fetched_at: Instant,
    asked_at: Instant,
    next_fetch: Instant,
    failure: Option<String>,
    last_used: Instant,
}

#[derive(Default)]
pub(super) struct LinkedCatalogs {
    entries: DashMap<LinkedKey, CachedCatalog>,
    /// Held by the one fetch that runs for a key.
    fetching: DashMap<LinkedKey, Arc<Mutex<()>>>,
    /// Moves on when lists are forgotten, so that a fetch which started before
    /// cannot bring one back.
    generation: AtomicU64,
}

impl LinkedCatalogs {
    fn read(&self, key: &LinkedKey) -> LinkedState {
        let Some(mut entry) = self.entries.get_mut(key) else {
            return LinkedState::default();
        };
        entry.last_used = Instant::now();
        LinkedState {
            catalog: entry.catalog.clone(),
            failure: entry.failure.clone(),
            labby: entry
                .catalog
                .as_ref()
                .is_some_and(|catalog| !catalog.revision.is_empty()),
            ..LinkedState::default()
        }
    }

    /// Whether the last fetch ended moments ago, so that another would only
    /// repeat it.
    fn just_fetched(&self, key: &LinkedKey) -> bool {
        self.entries
            .get(key)
            .is_some_and(|entry| entry.asked_at.elapsed() < REASK)
    }

    /// Whether the list may be used without asking again, and whether it may
    /// still be used while a refresh runs.
    fn currency(&self, key: &LinkedKey) -> (bool, bool) {
        self.entries.get(key).map_or((false, false), |entry| {
            let now = Instant::now();
            (
                now < entry.next_fetch,
                // After a failure the next answer is not waited for either: a
                // linked Labby that is down costs a wait once.
                entry.failure.is_some()
                    || entry.catalog.is_some()
                        && now.duration_since(entry.fetched_at) < STALE_LIMIT,
            )
        })
    }

    fn store(&self, key: LinkedKey, generation: u64, fetched: Result<Fetched, String>) {
        if self.generation.load(Ordering::Acquire) != generation {
            return;
        }
        let now = Instant::now();
        let mut entry = self.entries.entry(key).or_insert_with(|| CachedCatalog {
            catalog: None,
            fetched_at: now,
            asked_at: now,
            next_fetch: now,
            failure: None,
            last_used: now,
        });
        entry.asked_at = now;
        match fetched {
            Ok(fetched) => {
                let partial = match fetched {
                    Fetched::New(catalog) => {
                        let partial = catalog.partial;
                        entry.catalog = Some(Arc::new(catalog));
                        partial
                    }
                    Fetched::Unchanged { partial } => partial,
                };
                entry.fetched_at = now;
                entry.failure = None;
                entry.next_fetch = now + if partial { PARTIAL_FRESH } else { FRESH };
            }
            Err(error) => {
                entry.failure = Some(error);
                entry.next_fetch = now + RETRY_AFTER;
            }
        }
        drop(entry);
        if self.entries.len() > MAX_LISTS {
            self.entries
                .retain(|_, entry| now.duration_since(entry.last_used) < IDLE);
            self.fetching.retain(|_, gate| Arc::strong_count(gate) > 1);
        }
    }

    /// Forget what NAME showed SUBJECT, or everyone when `None`.
    pub(super) fn forget(&self, name: &str, subject: Option<&str>) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.entries.retain(|(upstream, _, owner), _| {
            upstream != name || subject.is_some_and(|subject| owner.as_deref() != Some(subject))
        });
    }

    pub(super) fn clear(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.entries.clear();
    }
}

/// Whether the server at PEER is a Labby that lists what is behind it.
fn declares_linked(peer: &Peer<RoleClient>) -> bool {
    peer.peer_info().is_some_and(|info| {
        info.capabilities
            .extensions
            .as_ref()
            .is_some_and(|extensions| extensions.contains_key(LINKED_EXTENSION_KEY))
    })
}

impl UpstreamPool {
    /// What is behind the linked Labby CONFIG for SUBJECT. Empty for an
    /// upstream that is not a Labby, or one too old to say.
    pub(crate) async fn linked_catalog(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
        lookup: LinkedLookup,
    ) -> LinkedState {
        let subject = match (config.oauth.is_some(), subject) {
            (true, Some(subject)) => Some(subject),
            (true, None) => return LinkedState::default(),
            (false, _) => None,
        };
        let peer = self.connected_peer(config, subject).await;
        let connected = peer.is_some();
        if peer.as_ref().is_some_and(|peer| !declares_linked(peer)) {
            return LinkedState {
                connected,
                ..LinkedState::default()
            };
        }
        let key = (
            config.name.clone(),
            crate::gateway::code_mode::catalog_cache::fingerprint(config),
            subject.map(str::to_owned),
        );
        let (current, usable) = self.linked.currency(&key);
        let refresh = matches!(lookup, LinkedLookup::Refresh(_));
        let state = |connected: bool, pending: bool| {
            let known = self.linked.read(&key);
            LinkedState {
                connected,
                pending,
                labby: connected || known.labby,
                ..known
            }
        };
        if current && (!refresh || self.linked.just_fetched(&key))
            || (!connected && !lookup.connects())
        {
            return state(connected, false);
        }

        let gate = Arc::clone(&self.linked.fetching.entry(key.clone()).or_default());
        if let Ok(turn) = Arc::clone(&gate).try_lock_owned() {
            let pool = self.clone();
            let config = config.clone();
            let key = key.clone();
            let cancel = self.skills_refresh_cancel.clone();
            self.skills_refresh_tasks.spawn(async move {
                let _turn = turn;
                let generation = pool.linked.generation.load(Ordering::Acquire);
                let fetched = tokio::select! {
                    () = cancel.cancelled() => return,
                    fetched = tokio::time::timeout(
                        DISCOVERY_TIMEOUT,
                        pool.fetch_linked(&config, &key, peer),
                    ) => fetched.unwrap_or_else(|_| {
                        Err(format!(
                            "it did not list its tools within {}s",
                            DISCOVERY_TIMEOUT.as_secs()
                        ))
                    }),
                };
                if let Err(error) = &fetched {
                    tracing::warn!(
                        surface = "dispatch",
                        service = "upstream.pool",
                        action = "linked.list",
                        upstream = %config.name,
                        error = %error,
                        "could not list what is behind a linked Labby"
                    );
                }
                pool.linked.store(key, generation, fetched);
            });
        }
        if usable && !refresh {
            return state(connected, true);
        }
        let pending = tokio::time::timeout(lookup.wait(), gate.lock())
            .await
            .is_err();
        let peer = self.connected_peer(config, key.2.as_deref()).await;
        if peer.as_ref().is_some_and(|peer| !declares_linked(peer)) {
            return LinkedState {
                connected: true,
                ..LinkedState::default()
            };
        }
        state(peer.is_some(), pending)
    }

    /// Whether CONFIG has shown SUBJECT that it is a linked Labby, so that
    /// connecting to it again is worth it.
    pub(crate) fn knows_linked(&self, config: &UpstreamConfig, subject: Option<&str>) -> bool {
        self.linked.entries.iter().any(|entry| {
            let (name, _, owner) = entry.key();
            *name == config.name
                && owner.as_deref() == subject.filter(|_| config.oauth.is_some())
                && entry
                    .catalog
                    .as_ref()
                    .is_some_and(|catalog| !catalog.revision.is_empty())
        })
    }

    /// Whether the shared connection to NAME ever completed a handshake.
    pub(crate) async fn has_answered(&self, name: &str) -> bool {
        self.catalog
            .read()
            .await
            .get(name)
            .is_some_and(|entry| entry.supports_skills.is_some())
    }

    /// The open connection a call to CONFIG for SUBJECT would use. Never opens
    /// one.
    async fn connected_peer(
        &self,
        config: &UpstreamConfig,
        subject: Option<&str>,
    ) -> Option<Peer<RoleClient>> {
        let peer = match subject {
            Some(subject) => self
                .subject_connections
                .read()
                .await
                .get(&(config.name.clone(), subject.to_owned()))
                .map(|connection| connection.peer.clone()),
            None => self
                .connections
                .read()
                .await
                .get(&config.name)
                .map(|connection| connection.peer.clone()),
        };
        peer.filter(|peer| !peer.is_transport_closed())
    }
}

/// Whether TOOL is behind a linked Labby. A call to it carries the marker, and
/// its descriptor is not among the ones the link lists itself.
#[must_use]
pub(crate) fn is_linked_tool(tool: &Tool) -> bool {
    tool.meta
        .as_ref()
        .is_some_and(|meta| meta.0.contains_key(LINKED_EXTENSION_KEY))
}

/// The linked Labby's own tool that runs Code Mode.
pub(crate) const CODE_MODE_TOOL: &str = "codemode";

#[cfg(test)]
#[path = "linked_tests.rs"]
mod tests;
