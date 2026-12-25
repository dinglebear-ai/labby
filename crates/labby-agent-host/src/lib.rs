//! Agent Host Protocol (AHP) host for Labby.
//!
//! The host speaks AHP 1.1 to any number of clients over one WebSocket and
//! drives coding agents over ACP v1 through their official adapters
//! (`claude-agent-acp`, `codex-acp`), each under a chosen account. Every
//! client subscribed to a session sees the same ordered action stream, and
//! every agent session gets a Labby MCP endpoint scoped to its owner.
//!
//! This crate is surface-neutral: the HTTP upgrade route, admin actions and
//! access-store bindings live in the `labby` product crate. See
//! `docs/services/AGENT_HOST.md` for the contract and module ownership.
//!
//! The modules below are filled by separate pull requests. The seams between
//! them are the types and traits in this root ([`ProviderRuntime`],
//! [`SessionStore`], [`AccountResolver`], [`ProviderEvent`]), so each part can
//! be built and tested against stand-ins for the others.

pub mod accounts;
pub mod host;
pub mod map;
pub mod mcp_token;
pub mod provider;
pub mod store;
pub mod usage;

mod error;
mod side_chat;
mod types;

pub use error::{AgentHostError, Result};
pub use types::{
    AccountId, AccountLaunch, AccountResolver, ForkPoint, KeptReply, LimitReached, McpEndpoint,
    OwnerId, ProviderEvent, ProviderEventSink, ProviderKind, ProviderRuntime, SecretValue,
    SessionExtras, SessionId, SessionRecord, SessionStore, StartSession, StartedSession,
    StoredSession, Turnstile,
};

/// Delete the folder `path` and all in it, if it is there. An agent can write
/// in such a folder and nest it as deep as it likes. The standard library
/// recurses into it, and Labby would die of a full stack; `rm` does not.
pub(crate) async fn remove_tree(path: &std::path::Path) -> std::io::Result<()> {
    if cfg!(windows) {
        return match tokio::fs::remove_dir_all(path).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    let removed = tokio::process::Command::new("rm")
        .args(["-rf", "--"])
        .arg(path)
        .output()
        .await?;
    if removed.status.success() {
        return Ok(());
    }
    // A line for each file it could not delete; the first says enough.
    let said = String::from_utf8_lossy(&removed.stderr);
    Err(std::io::Error::other(
        said.lines().next().unwrap_or("rm failed").to_owned(),
    ))
}
