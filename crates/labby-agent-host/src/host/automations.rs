//! Shared owner admission interface, retained for the fleet relay.

use std::future::Future;
use std::pin::Pin;

use crate::OwnerId;

/// Whether an owner may still have agents started for them, and what is done
/// for them besides. A connection proves the first; an automation runs without
/// one.
pub trait OwnerGate: Send + Sync {
    fn admits<'a>(
        &'a self,
        owner: &'a OwnerId,
    ) -> Pin<Box<dyn Future<Output = Admission> + Send + 'a>>;

    /// Call an MCP tool, named `upstream::tool`, with the owner's access, for a
    /// webhook of theirs. `Err` says why it failed, without what was sent or
    /// returned.
    fn call<'a>(
        &'a self,
        owner: &'a OwnerId,
        tool: &'a str,
        arguments: serde_json::Map<String, serde_json::Value>,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;
}

/// An [`OwnerGate`]'s answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// They may.
    Yes,
    /// They may not, and why.
    No(String),
    /// It cannot tell now, and why. A run then waits.
    Unknown(String),
}
