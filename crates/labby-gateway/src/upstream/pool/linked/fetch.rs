//! Asking one linked Labby for its list, and reading the answer.

use std::sync::Arc;

use labby_runtime::gateway_config::UpstreamConfig;
use labby_runtime::redact::sanitize_tool_text;
use rmcp::RoleClient;
use rmcp::model::{ClientRequest, CustomRequest, MetaObject, Tool};
use rmcp::service::{Peer, PeerRequestOptions, ServiceError};

use super::super::catalog_pagination::serialized_len;
use super::super::entries::resolve_request_exposure_policy;
use super::super::helpers::{cached_upstream_tool, max_response_bytes};
use super::super::linked_wire::{
    LINKED_EXTENSION_KEY, LINKED_LIST_METHOD, LinkedEntry, LinkedListParams, LinkedListResult,
    MAX_LINK_HOPS, instance_id, usable_name,
};
use super::{
    CODE_MODE_TOOL, LinkedCatalog, LinkedKey, LinkedSnippet, LinkedTool, MAX_LINKED_ENTRIES,
    MAX_PAGES, UpstreamPool, declares_linked,
};
use crate::upstream::types::UpstreamCapability;

#[derive(Debug)]
pub(super) enum Fetched {
    /// A new list, and whether it was still being built.
    New(LinkedCatalog, bool),
    Unchanged {
        partial: bool,
    },
}

#[derive(Debug)]
pub(super) enum FetchError {
    Service(ServiceError),
    /// The list is larger than this Labby takes from one link.
    Bounds,
}

impl From<ServiceError> for FetchError {
    fn from(error: ServiceError) -> Self {
        Self::Service(error)
    }
}

impl UpstreamPool {
    pub(super) async fn fetch_linked(
        &self,
        config: &UpstreamConfig,
        key: &LinkedKey,
        peer: Option<Peer<RoleClient>>,
    ) -> Result<Fetched, String> {
        let peer = match peer {
            Some(peer) => peer,
            None => match key.2.as_deref() {
                Some(subject) => {
                    self.ensure_lazy_upstream_entry(config).await;
                    self.acquire_subject_peer(config, subject)
                        .await
                        .map_err(|error| bounded(&error.to_string()))?
                }
                None => {
                    self.ensure_connection_for_upstream(config, None, None)
                        .await
                        .map_err(|error| bounded(&error.to_string()))?;
                    self.acquire_peer(&config.name, UpstreamCapability::Tools, "linked.list")
                        .await
                        .ok_or("it is not connected")?
                }
            },
        };
        if !declares_linked(&peer) {
            return Ok(Fetched::New(LinkedCatalog::default(), false));
        }
        let held = self
            .linked
            .entries
            .get(key)
            .and_then(|entry| {
                entry
                    .catalog
                    .as_ref()
                    .map(|catalog| catalog.revision.clone())
            })
            .filter(|revision| !revision.is_empty());
        // A list that changes between two pages starts over, once.
        let mut attempt = fetch_pages(config, &peer, held).await;
        if matches!(attempt, Err(FetchError::Service(ServiceError::McpError(_)))) {
            attempt = fetch_pages(config, &peer, None).await;
        }
        attempt.map_err(|error| match error {
            FetchError::Service(error) => bounded(
                &super::super::capability_call::bounded_service_error_text(&error),
            ),
            FetchError::Bounds => format!(
                "it lists more than the {MAX_LINKED_ENTRIES} entries or {} bytes taken from one linked Labby; narrow what it exposes",
                max_response_bytes()
            ),
        })
    }
}

/// Most gaps taken from one list. One is enough to ask about.
const MAX_GAPS: usize = 64;

fn bounded(error: &str) -> String {
    labby_runtime::agent_error::sanitize_error_text(error, 512)
}

/// Add a page to what was read so far. A part of the list under the revision of
/// the whole would never be completed, so a list over the limits is an error.
pub(super) fn add_page(
    entries: &mut Vec<serde_json::Value>,
    bytes: &mut usize,
    page: Vec<serde_json::Value>,
) -> Result<(), FetchError> {
    for entry in page {
        *bytes = bytes.saturating_add(serialized_len(&entry));
        if entries.len() >= MAX_LINKED_ENTRIES || *bytes > max_response_bytes() {
            return Err(FetchError::Bounds);
        }
        entries.push(entry);
    }
    Ok(())
}

async fn fetch_pages(
    config: &UpstreamConfig,
    peer: &Peer<RoleClient>,
    held: Option<String>,
) -> Result<Fetched, FetchError> {
    let mut params = LinkedListParams {
        via: vec![instance_id().to_owned()],
        cursor: None,
        revision: held,
    };
    let mut entries = Vec::new();
    let mut bytes = 0_usize;
    for _ in 0..MAX_PAGES {
        let page = request_page(config, peer, &params).await?;
        if page.unchanged && params.revision.is_some() {
            return Ok(Fetched::Unchanged {
                partial: page.partial,
            });
        }
        params.revision = None;
        add_page(&mut entries, &mut bytes, page.entries)?;
        match page.next_cursor {
            Some(cursor) if params.cursor.as_ref() == Some(&cursor) => {
                return Err(ServiceError::UnexpectedResponse.into());
            }
            Some(cursor) => params.cursor = Some(cursor),
            None => {
                let mut catalog = build_catalog(
                    config,
                    page.instance,
                    page.revision,
                    page.max_programmatic_response_bytes,
                    entries,
                );
                catalog.leads_back = page.leads_back;
                for path in page.gaps.into_iter().take(MAX_GAPS) {
                    if path.len() as u64 <= MAX_LINK_HOPS {
                        catalog.gaps.insert(
                            std::iter::once(catalog.instance.clone())
                                .chain(path)
                                .collect(),
                        );
                    }
                }
                return Ok(Fetched::New(catalog, page.partial));
            }
        }
    }
    Err(FetchError::Bounds)
}

async fn request_page(
    config: &UpstreamConfig,
    peer: &Peer<RoleClient>,
    params: &LinkedListParams,
) -> Result<LinkedListResult, ServiceError> {
    let params = serde_json::to_value(params).map_err(|_| ServiceError::UnexpectedResponse)?;
    let handle = peer
        .send_request_with_option(
            ClientRequest::CustomRequest(CustomRequest::new(LINKED_LIST_METHOD, Some(params))),
            PeerRequestOptions::no_options(),
        )
        .await?;
    let mut guard = super::super::tool_call_cancel::CancelUpstreamOnDrop::armed(
        handle.peer.clone(),
        &config.name,
        handle.id.clone(),
    );
    let response = handle.await_response().await;
    guard.disarm();
    super::super::skills_wire::decode(response?)
}

/// Keep the rows of a list that this Labby's `expose_tools` lets through and
/// that can be named. ENTRIES come from another server: a row this Labby cannot
/// read is left out alone.
pub(super) fn build_catalog(
    config: &UpstreamConfig,
    instance: String,
    revision: String,
    max_programmatic_response_bytes: u64,
    entries: Vec<serde_json::Value>,
) -> LinkedCatalog {
    let link: Arc<str> = Arc::from(config.name.as_str());
    let exposure = resolve_request_exposure_policy(&config.name, config.expose_tools.clone());
    let mut catalog = LinkedCatalog {
        revision,
        instance: instance.clone(),
        max_programmatic_response_bytes,
        ..LinkedCatalog::default()
    };
    let mut skipped = 0_usize;
    for entry in entries {
        let bytes = serialized_len(&entry);
        let is_tool = entry.get("kind").and_then(serde_json::Value::as_str) == Some("tool");
        let Ok(entry) = serde_json::from_value::<LinkedEntry>(entry) else {
            skipped += 1;
            if is_tool {
                catalog.gaps.insert(vec![instance.clone()]);
            }
            continue;
        };
        let through = |path: Vec<String>| {
            std::iter::once(instance.clone())
                .chain(path)
                .collect::<Vec<_>>()
        };
        match entry {
            LinkedEntry::Tool {
                namespace,
                mut tool,
                address,
                path,
            } => {
                let name = tool.name.to_string();
                if !usable_name(&namespace)
                    || !usable_name(&name)
                    || namespace.starts_with("__")
                    || crate::upstream::is_transport_local_tool(&tool)
                    || address.len() as u64 > MAX_LINK_HOPS + 1
                    || !address.iter().all(|name| usable_name(name))
                {
                    skipped += 1;
                    catalog.gaps.insert(vec![instance.clone()]);
                    continue;
                }
                let id = labby_codemode::namespaced_tool_id(&namespace, &name);
                tool.name = id.into();
                if !exposure.matches(&tool.name) {
                    tool.description = None;
                    tool.input_schema = Arc::default();
                    tool.output_schema = None;
                    tool.icons = None;
                    catalog.hidden.push(tool);
                    continue;
                }
                let mut tool = cached_upstream_tool(tool, &link).1;
                mark_linked(&mut tool.tool);
                if !address.is_empty() {
                    catalog.addresses.insert(namespace.clone(), address);
                }
                catalog.namespaces.entry(namespace).or_default().insert(
                    name,
                    LinkedTool {
                        tool,
                        path: through(path),
                        bytes,
                    },
                );
            }
            LinkedEntry::Snippet {
                name,
                description,
                tags,
                mut inputs,
                path,
            } => {
                // Another server wrote these texts, and agents read them.
                for input in inputs.values_mut() {
                    if let Some(text) = input.description.take() {
                        input.description = Some(sanitize_tool_text(&text, 512));
                    }
                }
                if labby_codemode::snippet::store::validate_snippet_name(
                    name.rsplit('.').next().unwrap_or(&name),
                )
                .is_err()
                    || !usable_name(&name)
                {
                    skipped += 1;
                    continue;
                }
                catalog.snippets.insert(
                    name,
                    LinkedSnippet {
                        description: description.map(|text| sanitize_tool_text(&text, 2048)),
                        tags: tags.iter().map(|tag| sanitize_tool_text(tag, 64)).collect(),
                        inputs,
                        path: through(path),
                        bytes,
                    },
                );
            }
        }
    }
    // Snippets run through the linked Labby's `codemode`.
    if !exposure.matches(CODE_MODE_TOOL) {
        catalog.snippets.clear();
    }
    if skipped > 0 {
        tracing::warn!(
            surface = "dispatch",
            service = "upstream.pool",
            action = "linked.list",
            upstream = %config.name,
            skipped,
            "left out entries of a linked Labby that this Labby cannot read or name"
        );
    }
    catalog
}

/// Mark TOOL as one behind a linked Labby. `cached_upstream_tool` removes the
/// key from what a server sends, so only `build_catalog` sets it.
pub(super) fn mark_linked(tool: &mut Tool) {
    tool.meta.get_or_insert_with(MetaObject::default).0.insert(
        LINKED_EXTENSION_KEY.to_owned(),
        serde_json::Value::Bool(true),
    );
}
