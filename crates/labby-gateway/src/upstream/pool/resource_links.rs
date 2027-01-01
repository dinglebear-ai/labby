//! Makes the resource URIs in upstream answers readable through Labby.
//!
//! `resources/list` gives an upstream's resource the URI
//! `lab://upstream/<name>/<native URI>`, and only that form can be read back.
//! Tool results, prompt messages and completed tasks name resources too, in
//! `resource_link` and embedded `resource` blocks, so those URIs get the same
//! prefix here. Each hop adds its own prefix and never parses the rest.
//!
//! A URI stays as the upstream sent it when no caller could read it back (the
//! upstream's resources are off, hidden by `expose_resources`, or not
//! declared) or need not (`ui://` keeps its native identity; `https://`,
//! `http://` and `data:` are opened by the client itself). Structured content,
//! text and `_meta` are never changed.
//!
//! The way back is undone: a tool or prompt argument that is exactly a URI
//! Labby gave one of this upstream's resources reaches it as its own URI, so a
//! link from one of its tools works as input for another.

use labby_runtime::gateway_config::UpstreamConfig;
use rmcp::RoleClient;
use rmcp::model::{
    CallToolResponse, CallToolResult, ContentBlock, DetailedTask, GetPromptResult, JsonObject,
    ResourceContents, ServerResult, TaskPayload,
};
use rmcp::service::Peer;
use serde_json::Value;

use super::UpstreamPool;
use super::capability::peer_declares_resources;
use super::catalog_publication::is_ui_resource_uri;
use super::entries::{resolve_request_resource_exposure_policy, resource_exposed};
use super::helpers::{gateway_resource_uri, native_resource_uri};
use crate::upstream::types::ToolExposurePolicy;

/// How one upstream's resource URIs are rewritten, if they are.
#[derive(Debug)]
pub(super) struct ResourceLinks(Option<ReadableResources>);

#[derive(Debug)]
struct ReadableResources {
    upstream: String,
    policy: ToolExposurePolicy,
}

impl ResourceLinks {
    pub(super) const UNCHANGED: Self = Self(None);

    /// The rule for an upstream whose live config the caller already holds.
    pub(super) fn for_config(config: &UpstreamConfig, peer: &Peer<RoleClient>) -> Self {
        Self(
            (config.serves_resources() && peer_declares_resources(peer)).then(|| {
                ReadableResources {
                    upstream: config.name.clone(),
                    policy: resolve_request_resource_exposure_policy(
                        &config.name,
                        config.expose_resources.clone(),
                    ),
                }
            }),
        )
    }

    fn uri(&self, uri: &mut String) {
        if let Some(readable) = &self.0
            && !opened_without_labby(uri)
            && resource_exposed(&readable.policy, uri)
        {
            *uri = gateway_resource_uri(&readable.upstream, uri);
        }
    }

    /// The arguments to send upstream, with this upstream's own URIs in them.
    /// A URI inside a longer text, or of another upstream, is left alone.
    pub(super) fn arguments(&self, mut arguments: Option<JsonObject>) -> Option<JsonObject> {
        if let Some(arguments) = &mut arguments {
            arguments
                .values_mut()
                .for_each(|value| self.argument(value));
        }
        arguments
    }

    fn argument(&self, value: &mut Value) {
        match value {
            Value::String(text) => {
                // `resources/list` prefixes web URIs too, so only `ui://`, which
                // it never does, is left out here.
                let native = self
                    .0
                    .as_ref()
                    .and_then(|readable| {
                        native_resource_uri(&readable.upstream, text).filter(|native| {
                            !is_ui_resource_uri(native)
                                && resource_exposed(&readable.policy, native)
                        })
                    })
                    .map(str::to_owned);
                if let Some(native) = native {
                    *text = native;
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.argument(item)),
            Value::Object(object) => object.values_mut().for_each(|value| self.argument(value)),
            _ => {}
        }
    }

    fn block(&self, block: &mut ContentBlock) {
        match block {
            ContentBlock::ResourceLink(link) => self.uri(&mut link.uri),
            ContentBlock::Resource(embedded) => match &mut embedded.resource {
                ResourceContents::TextResourceContents { uri, .. }
                | ResourceContents::BlobResourceContents { uri, .. } => self.uri(uri),
                _ => {}
            },
            _ => {}
        }
    }

    /// Callers that cap the response size measure the answer this returns: the
    /// prefix makes it longer than what the upstream sent.
    pub(super) fn tool_result(&self, mut result: CallToolResult) -> CallToolResult {
        result
            .content
            .iter_mut()
            .for_each(|block| self.block(block));
        result
    }

    pub(super) fn tool_response(&self, response: CallToolResponse) -> CallToolResponse {
        match response {
            CallToolResponse::Complete(result) => {
                CallToolResponse::Complete(self.tool_result(result))
            }
            other => other,
        }
    }

    pub(super) fn prompt(&self, mut result: GetPromptResult) -> GetPromptResult {
        for message in &mut result.messages {
            self.block(&mut message.content);
        }
        result
    }

    /// A completed task carries the `tools/call` result it stands for as plain
    /// JSON, so its blocks are found by their `type`.
    pub(super) fn task(&self, task: &mut DetailedTask) {
        let TaskPayload::Completed { result } = &mut task.payload else {
            return;
        };
        let Some(Value::Array(blocks)) = result.get_mut("content") else {
            return;
        };
        for block in blocks {
            let uri = match block.get("type").and_then(Value::as_str) {
                Some("resource_link") => block.get_mut("uri"),
                Some("resource") => block.pointer_mut("/resource/uri"),
                _ => None,
            };
            if let Some(Value::String(uri)) = uri {
                self.uri(uri);
            }
        }
    }

    /// Any answer a relay connection can receive. `resources/read` names the
    /// URI that was asked for instead (`normalize_resource_result_uri`).
    pub(super) fn server_result(&self, result: ServerResult) -> ServerResult {
        match result {
            ServerResult::CallToolResult(result) => {
                ServerResult::CallToolResult(self.tool_result(result))
            }
            ServerResult::GetPromptResult(result) => {
                ServerResult::GetPromptResult(self.prompt(result))
            }
            ServerResult::GetTaskResult(mut result) => {
                self.task(&mut result.task);
                ServerResult::GetTaskResult(result)
            }
            other => other,
        }
    }
}

/// Whether a client opens `uri` as it is, without reading it through Labby.
fn opened_without_labby(uri: &str) -> bool {
    is_ui_resource_uri(uri)
        || uri.split_once(':').is_some_and(|(scheme, _)| {
            ["https", "http", "data"]
                .iter()
                .any(|open| scheme.eq_ignore_ascii_case(open))
        })
}

impl UpstreamPool {
    /// The rule for a pooled upstream, from the same upstream list and catalog
    /// entry that `resources/read` checks.
    pub(super) async fn resource_links(
        &self,
        upstream_name: &str,
        peer: &Peer<RoleClient>,
    ) -> ResourceLinks {
        if !self
            .resource_upstreams
            .read()
            .await
            .iter()
            .any(|name| name == upstream_name)
        {
            return ResourceLinks::UNCHANGED;
        }
        let catalog = self.catalog.read().await;
        ResourceLinks(
            catalog
                .get(upstream_name)
                .filter(|entry| entry.proxy_resources && peer_declares_resources(peer))
                .map(|entry| ReadableResources {
                    upstream: upstream_name.to_owned(),
                    policy: entry.resource_exposure_policy.clone(),
                }),
        )
    }
}

#[cfg(test)]
#[path = "resource_links_tests.rs"]
mod tests;
