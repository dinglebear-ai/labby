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

mod error;
mod side_chat;
mod types;

pub use error::{AgentHostError, Result};
pub use types::{
    AccountId, AccountLaunch, AccountResolver, ForkPoint, McpEndpoint, OwnerId, ProviderEvent,
    ProviderEventSink, ProviderKind, ProviderRuntime, SecretValue, SessionExtras, SessionId,
    SessionRecord, SessionStore, StartSession, StartedSession, StoredSession, Turnstile,
};
