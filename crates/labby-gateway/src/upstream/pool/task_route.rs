//! Surface-neutral authorization snapshot attached to retained MCP task routes.

use std::collections::BTreeSet;

/// Authorization boundary captured when an upstream task handle is minted.
#[derive(Clone, Debug)]
pub struct TaskRouteAuthorization {
    pub(super) route_key: String,
    pub(super) allowed_upstreams: Option<BTreeSet<String>>,
    /// Upstreams this caller may not use now. Read for each request and never
    /// stored, so it is no part of a task's identity.
    pub(super) withheld_upstreams: BTreeSet<String>,
}

/// Two authorizations are the same route binding. What is withheld from the
/// caller can change between two requests for one task, and is checked apart.
impl PartialEq for TaskRouteAuthorization {
    fn eq(&self, other: &Self) -> bool {
        self.route_key == other.route_key && self.allowed_upstreams == other.allowed_upstreams
    }
}

impl Eq for TaskRouteAuthorization {}

impl TaskRouteAuthorization {
    pub fn new(route_key: impl Into<String>, allowed_upstreams: Option<BTreeSet<String>>) -> Self {
        Self {
            route_key: route_key.into(),
            allowed_upstreams,
            withheld_upstreams: BTreeSet::new(),
        }
    }

    /// Refuse this caller's requests for tasks of `upstreams`.
    #[must_use]
    pub fn withholding(mut self, upstreams: BTreeSet<String>) -> Self {
        self.withheld_upstreams = upstreams;
        self
    }

    pub fn root() -> Self {
        Self::new("root", None)
    }
}

/// Trusted metadata for one task RPC. Capabilities never come from persisted history.
#[derive(Clone)]
pub struct TaskCallContext {
    pub capabilities: rmcp::model::ClientCapabilities,
    pub cancellation: tokio_util::sync::CancellationToken,
}

impl Default for TaskCallContext {
    fn default() -> Self {
        Self {
            capabilities: rmcp::model::ClientCapabilities::builder()
                .enable_tasks()
                .build(),
            cancellation: tokio_util::sync::CancellationToken::new(),
        }
    }
}
