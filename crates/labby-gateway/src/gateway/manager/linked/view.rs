//! What one run sees behind the linked Labbys, and under which names.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use labby_codemode::snippet::store::{SnippetInfo, SnippetSource};
use labby_codemode::{CatalogDescriptor, CodeModeCatalogKind, NamespaceResolution};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::UpstreamConfig;

use super::snippets::LinkedSnippetTarget;
use crate::gateway::linked_names::qualified;
use crate::upstream::pool::linked::{LinkedCatalog, LinkedState, LinkedTool};
use crate::upstream::types::UpstreamTool;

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

    /// Whether NAME is a link to another Labby.
    pub(crate) fn is_labby(&self, name: &str) -> bool {
        self.links.get(name).is_some_and(|(_, state)| state.labby)
    }

    /// Whether some list is missing or was still being built.
    pub(super) fn incomplete(&self) -> bool {
        self.links.values().any(|(_, state)| {
            state.labby
                && state.failure.is_none()
                && (state.pending || state.catalog.as_ref().is_none_or(|catalog| catalog.partial))
        })
    }

    /// The namespace REQUESTED names, as this Labby shows it or as
    /// `<link>.<namespace>`. Spelling differences are ignored as for a
    /// configured upstream.
    pub(super) fn find(&self, requested: &str) -> Result<Option<&LinkedNamespace>, ToolError> {
        let mut known = BTreeMap::new();
        for namespace in &self.namespaces {
            known.insert(namespace.name.clone(), namespace);
            known
                .entry(qualified(&namespace.link, &namespace.remote))
                .or_insert(namespace);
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
    pub(crate) fn discovery_tools(&self, shown: &BTreeSet<&str>) -> Vec<UpstreamTool> {
        let mut rows = Vec::new();
        for namespace in &self.namespaces {
            if !self.listed(&namespace.link, shown) {
                continue;
            }
            let upstream: Arc<str> = Arc::from(namespace.name.as_str());
            for (name, linked) in namespace.tools() {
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
    /// `<link>.<name>`.
    pub(super) fn snippet_names(&self, local: &BTreeSet<String>) -> Vec<(String, &str, &str)> {
        let mut owners = BTreeMap::<&str, usize>::new();
        for (_, state) in self.links.values() {
            for name in state
                .catalog
                .iter()
                .flat_map(|catalog| catalog.snippets.keys())
            {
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
                let taken =
                    local.contains(name) || owners.get(name).is_some_and(|count| *count > 1);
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
                    .get(remote)?;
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
                    name,
                }))
            })
            .collect()
    }

    /// Show prompts and resources that a linked Labby passes on from a
    /// namespace behind it under that namespace. Their `prompt:` and `uri:`
    /// tags keep the full address, which still works.
    pub(crate) fn name_metadata(&self, entries: &mut [CatalogDescriptor]) {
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
            let native = native.strip_prefix("lab://upstream/").unwrap_or(native);
            let Some((remote, rest)) = native.split_once('/') else {
                continue;
            };
            if let Some(namespace) = self
                .namespaces
                .iter()
                .find(|namespace| namespace.link == entry.namespace && namespace.remote == remote)
            {
                entry.id = format!("{kind}::{}::{rest}", namespace.name);
                entry.namespace.clone_from(&namespace.name);
            }
        }
    }

    pub(super) fn snippet(&self, requested: &str) -> Vec<LinkedSnippetTarget> {
        self.links
            .iter()
            .filter_map(|(link, (_, state))| {
                let catalog = state.catalog.as_ref()?;
                let name = catalog.snippets.keys().find(|name| {
                    name.as_str() == requested || qualified(link, name) == requested
                })?;
                Some(LinkedSnippetTarget {
                    link: link.clone(),
                    name: name.clone(),
                    response_bytes: (catalog.max_programmatic_response_bytes > 0)
                        .then_some(catalog.max_programmatic_response_bytes),
                })
            })
            .collect()
    }
}

impl LinkedNamespace {
    pub(super) fn tools(&self) -> impl Iterator<Item = (&String, &LinkedTool)> {
        self.catalog
            .namespaces
            .get(&self.remote)
            .into_iter()
            .flatten()
    }
}
