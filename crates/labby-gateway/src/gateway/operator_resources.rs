//! Labby's own live documents (`lab://gateway/status` and the like): what they
//! are called, how much they matter, and when what they say last changed.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use jiff::Timestamp;
use labby_runtime::catalog_notify::SUBSCRIBABLE_META_KEY;
use rmcp::model::{Annotations, Resource, Role};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::GatewayEnrichmentScope;
use super::manager::GatewayManager;

pub const STATUS_URI: &str = "lab://gateway/status";
pub const SERVERS_URI: &str = "lab://gateway/servers";
pub const LIMITS_URI: &str = "lab://gateway/limits";
pub const CAPABILITIES_URI: &str = "lab://capabilities";

/// Most documents whose last change is remembered. One document counts once for
/// each way callers see it.
const MAX_REMEMBERED: usize = 1_024;

struct OperatorResource {
    uri: &'static str,
    name: &'static str,
    description: &'static str,
    priority: f32,
}

const OPERATOR_RESOURCES: [OperatorResource; 4] = [
    OperatorResource {
        uri: SERVERS_URI,
        name: "Gateway servers",
        description: "Connected MCP servers, with their health and how much each offers",
        priority: 0.7,
    },
    OperatorResource {
        uri: STATUS_URI,
        name: "Gateway status",
        description: "Connection state, counts and last error of each connected MCP server",
        priority: 0.7,
    },
    OperatorResource {
        uri: LIMITS_URI,
        name: "Code Mode limits",
        description: "Current time, size and storage limits of Code Mode runs",
        priority: 0.3,
    },
    OperatorResource {
        uri: CAPABILITIES_URI,
        name: "Capability overview",
        description: "Connected MCP servers and how to discover what they offer",
        priority: 0.6,
    },
];

/// Whether `uri` is a document that can change while Labby runs and that is
/// cheap enough to compare again and again. Who may read it is a separate
/// question.
#[must_use]
pub fn is_live_document(uri: &str) -> bool {
    OPERATOR_RESOURCES
        .iter()
        .any(|resource| resource.uri == uri)
}

/// The resource to list for one of the live documents.
///
/// # Panics
///
/// Panics if `uri` is not one of them.
#[must_use]
pub fn listed(uri: &str, changed: Option<Timestamp>) -> Resource {
    let resource = OPERATOR_RESOURCES
        .iter()
        .find(|resource| resource.uri == uri)
        .expect("only a live document is listed here");
    let mut annotations = Annotations::default()
        .with_audience(vec![Role::User, Role::Assistant])
        .with_priority(resource.priority);
    annotations.last_modified = changed.map(|changed| changed.to_string());
    let mut listed = Resource::new(resource.uri, resource.name)
        .with_description(resource.description)
        .with_mime_type("application/json")
        .with_annotations(annotations);
    mark_subscribable(&mut listed, true);
    listed
}

/// Say in `resource` whether an app that subscribes to it is told of changes.
pub fn mark_subscribable(resource: &mut Resource, subscribable: bool) {
    resource
        .meta
        .get_or_insert_default()
        .0
        .insert(SUBSCRIBABLE_META_KEY.to_owned(), subscribable.into());
}

/// What one document said when it was last looked at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Observed {
    /// Differs whenever the document says something else.
    pub fingerprint: [u8; 32],
    /// When it was first seen to say this. The change itself can be older, but
    /// nobody was given this content before.
    pub since: Timestamp,
}

/// Remembers since when each document says what it says.
#[derive(Default)]
pub(super) struct DocumentHistory(Mutex<HashMap<[u8; 32], (Observed, u64)>>);

impl DocumentHistory {
    fn observe(&self, viewer: [u8; 32], fingerprint: [u8; 32], now: Timestamp) -> Observed {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let turn = seen.values().map(|(_, turn)| *turn).max().unwrap_or(0) + 1;
        if let Some((observed, used)) = seen.get_mut(&viewer) {
            *used = turn;
            if observed.fingerprint != fingerprint {
                *observed = Observed {
                    fingerprint,
                    since: now,
                };
            }
            return *observed;
        }
        if seen.len() >= MAX_REMEMBERED
            && let Some(oldest) = seen
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(viewer, _)| *viewer)
        {
            seen.remove(&oldest);
        }
        let observed = Observed {
            fingerprint,
            since: now,
        };
        seen.insert(viewer, (observed, turn));
        observed
    }
}

/// `document` without what moves with ordinary use of a server or with time
/// alone: counters, and whether counts of what it offers are fresh. Both are in
/// the document for whoever reads it, and no reason to read it.
fn without_counters(document: &Value) -> Value {
    let mut document = document.clone();
    for row in document.as_array_mut().into_iter().flatten() {
        if let Some(row) = row.as_object_mut() {
            row.remove("header_recovery");
            let observed = row.get_mut("capability_observation");
            let families = observed.and_then(Value::as_object_mut);
            for family in families
                .into_iter()
                .flat_map(|families| families.values_mut())
            {
                if family["state"] == "stale" {
                    family["state"] = "known".into();
                }
            }
        }
    }
    document
}

impl GatewayManager {
    /// Note what a live document says to callers that see it through `scope`.
    pub fn observe_operator_document(
        &self,
        uri: &str,
        scope: &GatewayEnrichmentScope,
        document: &Value,
    ) -> Observed {
        let viewer = serde_json::json!([uri, scope.oauth_subject, scope.route_visible_upstreams]);
        self.operator_documents.observe(
            Sha256::digest(viewer.to_string()).into(),
            Sha256::digest(without_counters(document).to_string()).into(),
            Timestamp::now(),
        )
    }
}

#[cfg(test)]
mod tests;
