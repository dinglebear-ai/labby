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
//! out until a refresh works again. The names outlive the list itself: what a
//! name means must not change because a link lost its connection.
//!
//! Lists are kept per OAuth subject: each is what the linked Labby shows that
//! one identity.

use std::collections::{BTreeMap, BTreeSet};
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
use super::linked_wire::{LINKED_EXTENSION_KEY, MAX_LINK_HOPS, NOT_LISTED_REVISION};

mod fetch;
use fetch::Fetched;

/// How long a complete list is used before it is asked for again.
const FRESH: Duration = Duration::from_secs(30);
/// The same for a list that the linked Labby said was still being built.
const PARTIAL_FRESH: Duration = Duration::from_secs(2);
/// Oldest list served while its refresh runs behind it.
const STALE_LIMIT: Duration = Duration::from_mins(10);
/// How long after a failed fetch the next one is not waited for.
const FAILURE_HOLD: Duration = Duration::from_mins(1);
/// Wait after a failed fetch before the next one.
const RETRY_AFTER: Duration = Duration::from_secs(5);
/// A list this young is not asked for again, even for a name it lacks.
const REASK: Duration = Duration::from_secs(2);
/// Drop a list nobody asked for in this long.
const IDLE: Duration = Duration::from_mins(30);
const MAX_LISTS: usize = 256;
const MAX_PAGES: usize = 64;
/// Most rows taken from one linked Labby. Higher than one server's
/// configurable per-upstream tool limit: this is everything behind it.
const MAX_LINKED_ENTRIES: usize = 5_000;

/// One tool behind a linked Labby.
#[derive(Debug, Clone)]
pub(crate) struct LinkedTool {
    /// The descriptor under the name the linked Labby takes it by,
    /// `<namespace>::<tool>`, with the link as its upstream.
    pub(crate) tool: UpstreamTool,
    /// Instance ids of the Labbys a call goes through, nearest first.
    pub(crate) path: Vec<String>,
    /// Size of the row as it was sent.
    pub(crate) bytes: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct LinkedSnippet {
    pub(crate) bytes: usize,
    pub(crate) description: Option<String>,
    pub(crate) tags: Vec<String>,
    pub(crate) inputs: BTreeMap<String, SnippetInputSpec>,
    pub(crate) path: Vec<String>,
}

/// Everything one linked Labby shows one caller.
#[derive(Debug, Clone, Default)]
pub(crate) struct LinkedCatalog {
    pub(crate) revision: String,
    pub(crate) max_programmatic_response_bytes: u64,
    /// Tools by the linked Labby's namespace, then by tool name.
    pub(crate) namespaces: BTreeMap<String, BTreeMap<String, LinkedTool>>,
    /// Upstream names that lead to a namespace from the linked Labby, for the
    /// ones that are not its own upstreams.
    pub(crate) addresses: BTreeMap<String, Vec<String>>,
    pub(crate) snippets: BTreeMap<String, LinkedSnippet>,
    /// Tools that this Labby does not show, but that code over there can call.
    /// Only their names and labels are kept.
    pub(crate) hidden: Vec<Tool>,
    /// Labbys of whose tools some are in no list, as the way to them. The first
    /// is the linked one, when it listed a tool that cannot be read here.
    pub(crate) gaps: BTreeSet<Vec<String>>,
    pub(crate) instance: String,
    /// It can also call tools of this Labby, which it does not list.
    pub(crate) leads_back: bool,
}

impl LinkedCatalog {
    /// Whether the linked Labby lists what is behind it. One without Code Mode
    /// answers too, but has every tool in its `tools/list`.
    pub(crate) fn lists(&self) -> bool {
        self.revision != NOT_LISTED_REVISION
    }

    #[cfg(test)]
    pub(crate) fn not_listed() -> Self {
        Self {
            revision: NOT_LISTED_REVISION.into(),
            ..Self::default()
        }
    }
}

/// The names in a linked Labby's last list.
#[derive(Debug, Clone, Default)]
pub(crate) struct LinkedNames {
    pub(crate) namespaces: BTreeSet<String>,
    pub(crate) snippets: BTreeSet<String>,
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
    /// What it last listed, also when the list itself is gone.
    pub(crate) names: Option<Arc<LinkedNames>>,
    /// The linked Labby was still building its list.
    pub(crate) partial: bool,
    /// The list is recent enough to be used without asking again.
    pub(crate) current: bool,
    /// The connection to it is open.
    pub(crate) connected: bool,
    /// The server is a Labby that lists what is behind it.
    pub(crate) labby: bool,
    /// A fetch is still running.
    pub(crate) pending: bool,
    /// Why the last fetch failed, while that still holds.
    pub(crate) failure: Option<String>,
}

impl LinkedState {
    /// Nothing is known yet of what is behind it, and an answer is due.
    pub(crate) fn waiting(&self) -> bool {
        self.names.is_none()
            && self.failure.is_none()
            && self.catalog.is_none()
            && (self.pending || self.connected && self.labby)
    }
}

/// Upstream, configuration fingerprint, OAuth subject. The fingerprint makes a
/// changed address or exposure a different list.
type LinkedKey = (String, String, Option<String>);

struct CachedCatalog {
    catalog: Option<Arc<LinkedCatalog>>,
    /// Set once it has shown that it is a linked Labby.
    names: Option<Arc<LinkedNames>>,
    partial: bool,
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
    /// Held by the one fetch that runs for a key, with the time it began.
    fetching: DashMap<LinkedKey, (Arc<Mutex<()>>, Instant)>,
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
            names: entry.names.clone(),
            partial: entry.partial,
            current: entry.failure.is_none() && Instant::now() < entry.next_fetch,
            failure: entry.failure.clone(),
            labby: entry.names.is_some(),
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
                // After a failure the next answers are not waited for either: a
                // linked Labby that is down costs a wait now and then.
                if entry.failure.is_some() {
                    now.duration_since(entry.asked_at) < FAILURE_HOLD
                } else {
                    entry.catalog.is_some() && now.duration_since(entry.fetched_at) < STALE_LIMIT
                },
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
            names: None,
            partial: false,
            fetched_at: now,
            asked_at: now,
            next_fetch: now,
            failure: None,
            last_used: now,
        });
        entry.asked_at = now;
        match fetched {
            Ok(fetched) => {
                let (Fetched::New(_, partial) | Fetched::Unchanged { partial }) = fetched;
                if let Fetched::New(catalog, _) = fetched {
                    entry.names = names_after(entry.names.take(), &catalog, partial);
                    entry.catalog = Some(Arc::new(catalog));
                }
                entry.partial = partial;
                entry.fetched_at = now;
                entry.failure = None;
                entry.next_fetch = match (&entry.catalog, partial) {
                    // The list that did not change was dropped meanwhile.
                    (None, _) => now,
                    (Some(_), true) => now + PARTIAL_FRESH,
                    (Some(_), false) => now + FRESH,
                };
            }
            Err(error) => {
                entry.failure = Some(error);
                entry.next_fetch = now + RETRY_AFTER;
            }
        }
        drop(entry);
        if self.entries.len() > MAX_LISTS {
            self.make_room(now);
        }
    }

    /// Drop idle lists, and the longest unused ones above `MAX_LISTS`.
    fn make_room(&self, now: Instant) {
        self.entries
            .retain(|_, entry| now.duration_since(entry.last_used) < IDLE);
        let mut used = self
            .entries
            .iter()
            .map(|entry| (entry.last_used, entry.key().clone()))
            .collect::<Vec<_>>();
        used.sort_unstable();
        for (_, key) in used.iter().take(used.len().saturating_sub(MAX_LISTS)) {
            self.entries.remove(key);
        }
        self.fetching
            .retain(|_, (gate, _)| Arc::strong_count(gate) > 1);
    }

    /// Forget what NAME showed SUBJECT, or everyone when `None`. Only the names
    /// stay, so that no other link takes them while NAME is away.
    pub(super) fn forget(&self, name: &str, subject: Option<&str>) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.entries.retain(|(upstream, _, owner), entry| {
            if upstream != name || subject.is_some_and(|subject| owner.as_deref() != Some(subject))
            {
                return true;
            }
            entry.catalog = None;
            entry.failure = None;
            entry.partial = false;
            entry.next_fetch = Instant::now();
            entry.names.is_some()
        });
    }

    pub(super) fn clear(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.entries.clear();
    }
}

/// The names a link holds once it listed CATALOG. A list that is still being
/// built does not give up any that were there BEFORE.
fn names_after(
    before: Option<Arc<LinkedNames>>,
    catalog: &LinkedCatalog,
    partial: bool,
) -> Option<Arc<LinkedNames>> {
    if catalog.revision.is_empty() {
        return None;
    }
    let mut names = match before {
        Some(before) if partial => (*before).clone(),
        _ => LinkedNames::default(),
    };
    names.namespaces.extend(catalog.namespaces.keys().cloned());
    names.snippets.extend(catalog.snippets.keys().cloned());
    Some(Arc::new(names))
}

/// Whether the server at PEER is a Labby that lists what is behind it.
pub(super) fn declares_linked(peer: &Peer<RoleClient>) -> bool {
    linked_instance(peer).is_some()
}

/// Instance id of the linked Labby at PEER, or `None` for any other server.
pub(super) fn linked_instance(peer: &Peer<RoleClient>) -> Option<String> {
    let info = peer.peer_info()?;
    let settings = (info.capabilities.extensions.as_ref()?).get(LINKED_EXTENSION_KEY)?;
    let instance = settings.get("instance").and_then(|id| id.as_str());
    Some(instance.unwrap_or_default().to_owned())
}

/// Whether a list for the Labbys in VIA may ask PEER: not if it is one of them.
pub(super) fn may_ask(peer: &Peer<RoleClient>, via: &[String]) -> bool {
    via.is_empty()
        || linked_instance(peer)
            .is_none_or(|id| via.len() < MAX_LINK_HOPS as usize && !via.contains(&id))
}

impl UpstreamPool {
    /// The upstreams in ALLOWED for a list that the Labbys in VIA wait for: the
    /// ones here, and the links, without those to a Labby in VIA. An answer may
    /// wait for the first, but not for the others: they may be waiting for it.
    pub async fn split_links(
        &self,
        allowed: Option<&BTreeSet<String>>,
        via: &[String],
    ) -> (BTreeSet<String>, BTreeSet<String>) {
        let mut links = BTreeMap::new();
        for (name, connection) in self.connections.read().await.iter() {
            links.extend(linked_instance(&connection.peer).map(|id| (name.clone(), id)));
        }
        for ((name, _), connection) in self.subject_connections.read().await.iter() {
            links.extend(linked_instance(&connection.peer).map(|id| (name.clone(), id)));
        }
        let catalog = self.catalog.read().await;
        let names = (catalog.keys().chain(links.keys()))
            .filter(|name| allowed.is_none_or(|allowed| allowed.contains(*name)));
        let (linked, here): (BTreeSet<_>, _) =
            names.cloned().partition(|name| links.contains_key(name));
        let linked = linked
            .into_iter()
            .filter(|name| !via.contains(&links[name]));
        (here, linked.collect())
    }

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
        // Read before the connection is taken: a list from a connection that is
        // replaced meanwhile must not be kept.
        let generation = self.linked.generation.load(Ordering::Acquire);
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

        let gate = Arc::clone(
            &self
                .linked
                .fetching
                .entry(key.clone())
                .or_insert_with(|| (Arc::default(), Instant::now()))
                .0,
        );
        if let Ok(turn) = Arc::clone(&gate).try_lock_owned() {
            if let Some(mut fetch) = self.linked.fetching.get_mut(&key) {
                fetch.1 = Instant::now();
            }
            let pool = self.clone();
            let config = config.clone();
            let key = key.clone();
            let cancel = self.skills_refresh_cancel.clone();
            self.skills_refresh_tasks.spawn(async move {
                let _turn = turn;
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
        // One run can ask several times; together they wait once.
        let running = self
            .linked
            .fetching
            .get(&key)
            .map_or(Duration::ZERO, |fetch| fetch.1.elapsed());
        let pending = tokio::time::timeout(lookup.wait().saturating_sub(running), gate.lock())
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
                && entry.names.is_some()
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

    /// Whether the tools of NAME are known and a listing has them now.
    pub(crate) async fn lists_tools(&self, name: &str) -> bool {
        self.catalog
            .read()
            .await
            .get(name)
            .is_some_and(|entry| entry.supports_skills.is_some() && entry.tool_health.is_routable())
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
/// The same for a caller that may only read.
pub(crate) const CODE_MODE_READ_TOOL: &str = "codemode_read";

#[cfg(test)]
#[path = "linked_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "linked_list_tests.rs"]
mod list_tests;
