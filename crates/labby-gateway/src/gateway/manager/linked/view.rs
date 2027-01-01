//! What one run sees behind the linked Labbys, and under which names.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use labby_codemode::snippet::store::{SnippetInfo, SnippetSource};
use labby_codemode::{CatalogDescriptor, CodeModeCatalogKind, NamespaceResolution};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::UpstreamConfig;

use super::labels::CODE_TOOLS;
use super::snippets::LinkedSnippetTarget;
use crate::gateway::linked_names::{leading_link, public_names, qualified};
use crate::upstream::pool::entries::resolve_request_exposure_policy;
use crate::upstream::pool::linked::{
    CODE_MODE_READ_TOOL, CODE_MODE_TOOL, LinkedCatalog, LinkedState, LinkedTool,
};
use crate::upstream::types::UpstreamTool;

/// Most of the linked rows in one catalog, by the size they were sent in. The
/// catalog of a run has a limit too, and what is configured here goes first.
const DISCOVERY_BYTES: usize = 8 * 1024 * 1024;

/// What is left of [`DISCOVERY_BYTES`] for each link. Small links are served
/// first, so a very large one only costs itself.
pub(crate) struct DiscoveryRoom(BTreeMap<String, usize>);

impl DiscoveryRoom {
    fn take(&mut self, link: &str, bytes: usize) -> bool {
        let Some(left) = self.0.get_mut(link) else {
            return false;
        };
        let fits = bytes <= *left;
        *left = left.saturating_sub(bytes);
        fits
    }
}

/// One namespace behind a linked Labby.
pub(crate) struct LinkedNamespace {
    /// The name this Labby uses for it.
    pub(crate) name: String,
    /// The linked Labby it is behind.
    pub(crate) link: String,
    /// Its name there.
    pub(super) remote: String,
    pub(super) catalog: Arc<LinkedCatalog>,
}

/// What the linked Labbys a run may use have behind them.
#[derive(Default)]
pub(crate) struct LinkedView {
    pub(super) links: BTreeMap<String, (UpstreamConfig, LinkedState)>,
    pub(crate) namespaces: Vec<LinkedNamespace>,
}

impl LinkedView {
    /// The view of a caller that may use the links in ALLOWED (all of them when
    /// `None`). CONFIGURED are the names of every upstream, STATES what is known
    /// of the usable ones.
    pub(super) fn new(
        configured: &[String],
        states: Vec<(UpstreamConfig, LinkedState)>,
        allowed: Option<&BTreeSet<String>>,
    ) -> Self {
        // Names are worked out over every link, so what a name means does not
        // depend on who asks. Then only the caller's own links are kept.
        let known = states
            .iter()
            .filter_map(|(upstream, state)| {
                let names = state.names.as_ref()?;
                Some((
                    upstream.name.clone(),
                    names.namespaces.iter().cloned().collect(),
                ))
            })
            .collect();
        let waiting = states
            .iter()
            .filter(|(_, state)| state.waiting())
            .map(|(upstream, _)| upstream.name.as_str())
            .collect();
        let configured = configured.iter().map(String::as_str).collect::<Vec<_>>();
        let names = public_names(&configured, &known, &waiting);
        let links = states
            .into_iter()
            .filter(|(upstream, _)| allowed.is_none_or(|allowed| allowed.contains(&upstream.name)))
            .map(|(upstream, state)| (upstream.name.clone(), (upstream, state)))
            .collect::<BTreeMap<_, _>>();
        let namespaces = names
            .into_iter()
            .filter_map(|((link, remote), name)| {
                let catalog = links.get(&link)?.1.catalog.clone().unwrap_or_default();
                Some(LinkedNamespace {
                    name,
                    link,
                    remote,
                    catalog,
                })
            })
            .collect();
        Self { links, namespaces }
    }

    /// Whether the list of LINK needs no refresh.
    pub(super) fn current(&self, link: &str) -> bool {
        self.links.get(link).is_some_and(|(_, state)| state.current)
    }

    pub(crate) fn room(&self) -> DiscoveryRoom {
        self.room_in(DISCOVERY_BYTES)
    }

    pub(super) fn room_in(&self, mut left: usize) -> DiscoveryRoom {
        let mut sizes = self
            .links
            .iter()
            .filter_map(|(link, (_, state))| {
                let catalog = state.catalog.as_ref()?;
                let tools = catalog.namespaces.values().flatten();
                let bytes = tools.map(|(_, tool)| tool.bytes).sum::<usize>()
                    + catalog
                        .snippets
                        .values()
                        .map(|snippet| snippet.bytes)
                        .sum::<usize>();
                Some((bytes, link))
            })
            .collect::<Vec<_>>();
        sizes.sort_unstable();
        DiscoveryRoom(
            sizes
                .into_iter()
                .map(|(bytes, link)| {
                    let share = bytes.min(left);
                    left -= share;
                    if share < bytes {
                        tracing::warn!(
                            surface = "dispatch",
                            service = "gateway",
                            action = "linked.discovery",
                            upstream = %link,
                            bytes,
                            share,
                            "search leaves out part of what is behind a linked Labby: it is too large"
                        );
                    }
                    (link.clone(), share)
                })
                .collect(),
        )
    }

    pub(super) fn failure(&self, link: &str) -> Option<&str> {
        self.links.get(link)?.1.failure.as_deref()
    }

    /// Links whose rows discovery shows: the last list arrived, and the link is
    /// up. SHOWN holds the upstreams whose own tools the caller sees, which
    /// covers a connection that is reopened on demand.
    pub(super) fn listed(&self, link: &str, shown: &BTreeSet<&str>) -> bool {
        self.links.get(link).is_some_and(|(_, state)| {
            state.failure.is_none() && (state.connected || shown.contains(link))
        })
    }

    /// Whether TOOL, which upstream NAME lists itself, is left out for a Labby
    /// that asks: the entry tools of a linked Labby, and all of them when it also
    /// lists what is behind it.
    pub(super) fn leaves_out(&self, name: &str, tool: &str) -> bool {
        self.links.get(name).is_some_and(|(_, state)| {
            state.labby
                && (matches!(tool, CODE_MODE_TOOL | CODE_MODE_READ_TOOL)
                    || state.catalog.as_ref().is_none_or(|catalog| catalog.lists()))
        })
    }

    /// The Labbys behind the links whose code can call tools that no row here
    /// shows, as the way to each.
    pub(super) fn gaps(&self) -> BTreeSet<Vec<String>> {
        let mut gaps = BTreeSet::new();
        for (upstream, state) in self.links.values() {
            let Some(catalog) = &state.catalog else {
                continue;
            };
            gaps.extend(catalog.gaps.iter().cloned());
            let exposed =
                resolve_request_exposure_policy(&upstream.name, upstream.expose_tools.clone());
            if !catalog.hidden.is_empty() && CODE_TOOLS.iter().any(|tool| exposed.matches(tool)) {
                gaps.insert(vec![catalog.instance.clone()]);
            }
        }
        gaps
    }

    /// Whether the last fetch of some list failed.
    pub(super) fn failed(&self) -> bool {
        self.links
            .values()
            .any(|(_, state)| state.labby && state.failure.is_some())
    }

    /// Whether some list is missing or was still being built.
    pub(super) fn incomplete(&self) -> bool {
        self.links.values().any(|(_, state)| {
            state.labby
                && state.failure.is_none()
                && (state.pending || state.connected && (state.catalog.is_none() || state.partial))
        })
    }

    /// The namespace REQUESTED names, as this Labby shows it or as
    /// `<link>.<namespace>`. Spelling differences are ignored as for a
    /// configured upstream.
    pub(super) fn find(&self, requested: &str) -> Result<Option<&LinkedNamespace>, ToolError> {
        let mut known = BTreeMap::new();
        for namespace in &self.namespaces {
            known.insert(qualified(&namespace.link, &namespace.remote), namespace);
        }
        for namespace in &self.namespaces {
            known.entry(namespace.name.clone()).or_insert(namespace);
        }
        match labby_codemode::resolve_namespace_alias(requested, known.keys().map(String::as_str)) {
            NamespaceResolution::Resolved(name) => Ok(known.get(name).copied()),
            NamespaceResolution::Unknown => Ok(None),
            NamespaceResolution::Ambiguous(matches) => Err(ToolError::Sdk {
                sdk_kind: "invalid_param".to_string(),
                message: labby_codemode::ambiguous_namespace_message(requested, &matches),
            }),
        }
    }

    /// The names of every namespace, for guidance.
    pub(crate) fn names(&self) -> BTreeSet<String> {
        self.namespaces
            .iter()
            .map(|namespace| namespace.name.clone())
            .collect()
    }

    /// Rows for the Code Mode catalog, under this Labby's names.
    pub(crate) fn discovery_tools(
        &self,
        shown: &BTreeSet<&str>,
        room: &mut DiscoveryRoom,
    ) -> Vec<UpstreamTool> {
        let mut rows = Vec::new();
        for namespace in &self.namespaces {
            if !self.listed(&namespace.link, shown) {
                continue;
            }
            let upstream: Arc<str> = Arc::from(namespace.name.as_str());
            for (name, linked) in namespace.tools() {
                if !room.take(&namespace.link, linked.bytes) {
                    continue;
                }
                let mut row = linked.tool.clone();
                row.upstream_name = Arc::clone(&upstream);
                row.tool.name = name.clone().into();
                rows.push(row);
            }
        }
        rows
    }

    /// A Labby lists tools with a widget itself, also with Code Mode on. Keep
    /// such a row out of ROWS, the links' own, when the tool also has its own
    /// name here. `<link>::<tool>` still works.
    pub(crate) fn drop_repeated(&self, rows: &mut Vec<UpstreamTool>) {
        rows.retain(|row| {
            !self.namespaces.iter().any(|namespace| {
                namespace.link == row.upstream_name.as_ref()
                    && self.failure(&namespace.link).is_none()
                    && namespace.tools().any(|(name, linked)| {
                        *name == row.tool.name
                            && linked.tool.tool.description == row.tool.description
                    })
            })
        });
    }

    /// Every snippet behind the links as (this Labby's name for it, link, its
    /// name there). LOCAL snippets keep their names; a taken name is reached as
    /// `<link>.<name>`, which no other link's snippet can have.
    pub(super) fn snippet_names(&self, local: &BTreeSet<String>) -> Vec<(String, &str, &str)> {
        let mut owners = BTreeMap::<&str, usize>::new();
        for (_, state) in self.links.values() {
            for name in state.names.iter().flat_map(|names| &names.snippets) {
                *owners.entry(name).or_default() += 1;
            }
        }
        self.links
            .iter()
            .flat_map(|(link, (_, state))| {
                state
                    .catalog
                    .iter()
                    .flat_map(|catalog| catalog.snippets.keys())
                    .map(move |name| (link.as_str(), name.as_str()))
            })
            .map(|(link, name)| {
                let taken = local.contains(name)
                    || owners.get(name).is_some_and(|count| *count > 1)
                    || self.links.values().any(|(_, state)| state.waiting())
                    || leading_link(self.links.keys().map(String::as_str), name).is_some();
                let shown = if taken {
                    qualified(link, name)
                } else {
                    name.to_owned()
                };
                (shown, link, name)
            })
            .collect()
    }

    /// Catalog entries for the snippets behind the links.
    pub(crate) fn discovery_snippets(
        &self,
        shown: &BTreeSet<&str>,
        local: &BTreeSet<String>,
        room: &mut DiscoveryRoom,
    ) -> Vec<CatalogDescriptor> {
        self.snippet_names(local)
            .into_iter()
            .filter(|(_, link, _)| self.listed(link, shown))
            .filter_map(|(name, link, remote)| {
                let snippet = self
                    .links
                    .get(link)?
                    .1
                    .catalog
                    .as_ref()?
                    .snippets
                    .get(remote)
                    .filter(|snippet| room.take(link, snippet.bytes))?;
                Some(CatalogDescriptor::snippet(&SnippetInfo {
                    content_digest: None,
                    tools: None,
                    description: Some(snippet.description.clone().unwrap_or_else(|| {
                        format!("Code Mode snippet `{remote}` saved on `{link}`")
                    })),
                    tags: snippet.tags.clone(),
                    inputs: snippet.inputs.clone(),
                    source: SnippetSource::User,
                    path: std::path::PathBuf::new(),
                    shadowed: false,
                    // That Labby does not name the ones that are off there.
                    agent_access: true,
                    name,
                }))
            })
            .collect()
    }

    /// Show prompts and resources that a linked Labby passes on from a
    /// namespace behind it under that namespace. Their `prompt:` and `uri:`
    /// tags keep the full address, which still works.
    pub(crate) fn name_metadata(&self, entries: &mut [CatalogDescriptor]) {
        let places = self
            .namespaces
            .iter()
            .map(|namespace| (namespace, resource_prefix(&namespace.address())))
            .map(|(namespace, uri)| (namespace, uri, prompt_prefix(&namespace.address())))
            .collect::<Vec<_>>();
        for entry in entries {
            let kind = match entry.kind {
                CodeModeCatalogKind::Resource => "resource",
                CodeModeCatalogKind::Prompt => "prompt",
                _ => continue,
            };
            let Some(native) = entry
                .id
                .strip_prefix(&format!("{kind}::{}::", entry.namespace))
            else {
                continue;
            };
            if let Some((namespace, rest)) = places.iter().find_map(|(namespace, uri, prompt)| {
                let prefix = if kind == "resource" { uri } else { prompt };
                (namespace.link == entry.namespace)
                    .then(|| native.strip_prefix(prefix.as_str()))?
                    .map(|rest| (namespace, rest))
            }) {
                entry.id = format!("{kind}::{}::{rest}", namespace.name);
                entry.namespace.clone_from(&namespace.name);
            }
        }
    }

    /// The snippets that REQUESTED names: the one of the link it starts with, or
    /// else each with that name.
    pub(super) fn snippet(&self, requested: &str) -> Vec<LinkedSnippetTarget> {
        let qualified = self.snippets_where(|link, name| qualified(link, name) == requested);
        if !qualified.is_empty() || self.links.values().any(|(_, state)| state.waiting()) {
            return qualified;
        }
        self.snippets_where(|_, name| name == requested)
    }

    fn snippets_where(&self, wanted: impl Fn(&str, &str) -> bool) -> Vec<LinkedSnippetTarget> {
        self.links
            .iter()
            .filter_map(|(link, (_, state))| {
                let names = &state.names.as_ref()?.snippets;
                let name = names.iter().find(|name| wanted(link, name))?;
                Some(LinkedSnippetTarget {
                    link: link.clone(),
                    name: name.clone(),
                    response_bytes: state
                        .catalog
                        .as_ref()
                        .map(|catalog| catalog.max_programmatic_response_bytes)
                        .filter(|bytes| *bytes > 0),
                })
            })
            .collect()
    }
}

/// How a Labby starts the URIs of the resources at ADDRESS.
pub(crate) fn resource_prefix(address: &[String]) -> String {
    address
        .iter()
        .map(|name| format!("lab://upstream/{name}/"))
        .collect()
}

/// The same for the names of its prompts.
pub(crate) fn prompt_prefix(address: &[String]) -> String {
    address.iter().map(|name| format!("{name}/")).collect()
}

impl LinkedNamespace {
    /// Upstream names that lead to it from the linked Labby.
    pub(super) fn address(&self) -> Vec<String> {
        self.catalog
            .addresses
            .get(&self.remote)
            .cloned()
            .unwrap_or_else(|| vec![self.remote.clone()])
    }

    pub(super) fn tools(&self) -> impl Iterator<Item = (&String, &LinkedTool)> {
        self.catalog
            .namespaces
            .get(&self.remote)
            .into_iter()
            .flatten()
    }
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
