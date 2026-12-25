//! Session-scoped MCP endpoint handed to each agent: a token minted for the
//! session owner, resolved to their tools and revoked when the session ends.
//!
//! The host asks an [`McpTokens`] for an endpoint each time it starts or
//! resumes a session's adapter and passes it to the agent as an HTTP MCP
//! server in ACP `session/new`, `session/load` or `session/resume`. Minting
//! and checking the token belong to the product crate, which owns Labby's
//! signing keys: this crate only says when a session starts and ends.
//!
//! A token must never reach the agent host itself, so an agent cannot start
//! agents through Labby: the product mints it without the admin scope the
//! agent host requires.

use crate::{McpEndpoint, OwnerId, SessionId};

/// Name the agent sees for Labby's own MCP server.
pub const LABBY_MCP_SERVER: &str = "labby";

/// Mints and revokes the MCP endpoint of each agent session.
pub trait McpTokens: Send + Sync {
    /// A fresh endpoint for `session`, owned by `owner`, replacing any the
    /// session had. `Err` says why this Labby cannot mint one for the owner;
    /// the session then starts without Labby's tools, and clients are told.
    /// With `read_only` the endpoint serves only tools that change nothing.
    fn issue(
        &self,
        owner: &OwnerId,
        session: &SessionId,
        read_only: bool,
    ) -> Result<McpEndpoint, String>;

    /// The session's adapter stopped: its tokens stop working.
    fn revoke(&self, session: &SessionId);
}
