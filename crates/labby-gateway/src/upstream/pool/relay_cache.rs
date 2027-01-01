//! Relay connection identity, cached state, and bounded LRU lifecycle helpers.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use rmcp::model::ClientCapabilities;
use rmcp::service::Peer;
use rmcp::{RoleClient, RoleServer};

use super::UpstreamConnection;
use super::http_cancellation::HttpCancellationSender;
use super::relay::{RelayClientHandler, RelayRouteState};

/// Project request capabilities to the protocol fields supported by the relay.
///
/// Labby-owned extensions (Tasks, MCP Apps, Skills) are normalized to the
/// settings Labby relays. Every other extension and every `experimental`
/// entry passes through with its settings, bounded by
/// [`super::extensions::bounded_passthrough_map`], so an upstream sees what
/// the real client supports without Labby code per extension.
pub fn relay_client_capabilities(mut capabilities: ClientCapabilities) -> ClientCapabilities {
    capabilities.experimental =
        super::extensions::bounded_passthrough_map(capabilities.experimental.take());
    if let Some(sampling) = &mut capabilities.sampling {
        sampling.tools.iter_mut().for_each(serde_json::Map::clear);
        sampling.context.iter_mut().for_each(serde_json::Map::clear);
    }
    if let Some(extensions) = capabilities.extensions.take() {
        let mut owned = std::collections::BTreeMap::new();
        let mut passthrough = std::collections::BTreeMap::new();
        for (name, mut settings) in extensions {
            match name.as_str() {
                // An optional extension that Labby serves itself.
                key if labby_runtime::mcp_extensions::withholds_client_key(key) => {}
                rmcp::model::TASKS_EXTENSION_ID => {
                    settings.clear();
                    owned.insert(name, settings);
                }
                "io.modelcontextprotocol/ui" => {
                    const MIME: &str = "text/html;profile=mcp-app";
                    let supports_app = settings
                        .get("mimeTypes")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|types| types.iter().any(|item| item.as_str() == Some(MIME)));
                    if settings.contains_key("mimeTypes") && !supports_app {
                        continue;
                    }
                    settings.clear();
                    if supports_app {
                        settings.insert("mimeTypes".into(), serde_json::json!([MIME]));
                    }
                    owned.insert(name, settings);
                }
                "io.modelcontextprotocol/skills" => {
                    let directory = settings
                        .get("directoryRead")
                        .and_then(serde_json::Value::as_bool)
                        == Some(true);
                    settings.clear();
                    if directory {
                        settings.insert("directoryRead".into(), true.into());
                    }
                    owned.insert(name, settings);
                }
                // MCP files extension. Labby passes upload and download
                // targets through (see the labby crate's files_extension
                // module), so both directions are forwarded as bare markers.
                // A declaration for a revision Labby does not know is
                // dropped: the upstream must not see Labby claim it.
                super::extensions::FILES_EXTENSION_ID => {
                    if settings
                        .get("revision")
                        .is_some_and(|value| !value.is_null())
                    {
                        continue;
                    }
                    let upload = settings
                        .get("upload")
                        .is_some_and(serde_json::Value::is_object);
                    let download = settings
                        .get("download")
                        .is_some_and(serde_json::Value::is_object);
                    settings.clear();
                    if upload {
                        settings.insert("upload".into(), serde_json::json!({}));
                    }
                    if download {
                        settings.insert("download".into(), serde_json::json!({}));
                    }
                    owned.insert(name, settings);
                }
                // Event streams need no client settings; the key alone tells
                // the upstream the caller understands the extension.
                "io.modelcontextprotocol/events" => {
                    settings.clear();
                    owned.insert(name, settings);
                }
                _ => {
                    passthrough.insert(name, settings);
                }
            }
        }
        if let Some(passthrough) = super::extensions::bounded_passthrough_map(Some(passthrough)) {
            owned.extend(passthrough);
        }
        capabilities.extensions = (!owned.is_empty()).then_some(owned);
    }
    capabilities
}

/// Relay cache identity for a capability snapshot.
///
/// A SHA-256 digest of the canonical (key-sorted) JSON, so the key stays a
/// fixed 71 bytes however many extensions a client forwards, and two clients
/// that list the same settings in a different order share a connection.
pub(super) fn capability_fingerprint(capabilities: &ClientCapabilities) -> String {
    use sha2::{Digest, Sha256};
    let value = serde_json::to_value(capabilities)
        .expect("MCP client capabilities must serialize to a JSON object");
    let canonical =
        serde_json::to_vec(&canonical_json(value)).expect("canonical JSON value must serialize");
    format!("sha256:{}", hex::encode(Sha256::digest(canonical)))
}

fn canonical_json(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries = map.into_iter().collect::<Vec<_>>();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            serde_json::Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, canonical_json(value)))
                    .collect(),
            )
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(canonical_json).collect())
        }
        other => other,
    }
}

pub(super) type RelayCacheKey = (String, u64, Option<String>, String);

pub(super) struct RelayCachedConnection {
    pub(super) _connection: UpstreamConnection<RelayClientHandler>,
    pub(super) peer: Peer<RoleClient>,
    pub(super) capability_fingerprint: String,
    // Each acquired call keeps a clone until its terminal outcome.
    pub(super) active_calls: Arc<()>,
    pub(super) routes: Arc<RelayRouteState>,
    pub(super) cancellation_sender: Option<HttpCancellationSender>,
    pub(super) last_used: Instant,
}

impl RelayCachedConnection {
    pub(super) async fn rebind_downstream(&self, downstream: Peer<RoleServer>) {
        self._connection
            ._client_service
            .service()
            .rebind_downstream(downstream)
            .await;
    }
}

pub(super) fn evict_relay_lru_over_cap(
    cache: &mut HashMap<RelayCacheKey, RelayCachedConnection>,
    max_entries: usize,
    protect: &RelayCacheKey,
) -> Vec<(String, UpstreamConnection<RelayClientHandler>)> {
    let mut evicted = Vec::new();
    while cache.len() > max_entries {
        let lru_key = cache
            .iter()
            .filter(|(key, entry)| *key != protect && Arc::strong_count(&entry.active_calls) == 1)
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| key.clone());
        match lru_key {
            Some(key) => {
                if let Some(entry) = cache.remove(&key) {
                    evicted.push((key.0, entry._connection));
                }
            }
            None => break,
        }
    }
    evicted
}
