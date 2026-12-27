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
use serde_json::Value;

/// Name the agent sees for Labby's own MCP server.
pub const LABBY_MCP_SERVER: &str = "labby";

/// How many hex digits follow `labby_` in a [`unique_name`].
const UNIQUE_DIGITS: usize = 16;

/// A name for Labby's server that no agent configuration can hold already.
/// Codex uses a server of its own configuration before one of the same name
/// that the host gives it, so `labby` alone does not say whose tool is called.
pub(crate) fn unique_name() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    format!("{LABBY_MCP_SERVER}_{}", &id[..UNIQUE_DIGITS])
}

/// `text` with every [`unique_name`] in it as `labby`, or `None` when it has
/// none.
fn plain(text: &str) -> Option<String> {
    let hex = |byte: &u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("labby_") {
        let digits = at + "labby_".len();
        let end = digits + UNIQUE_DIGITS;
        let found = rest.as_bytes().get(digits..end);
        if found.is_some_and(|digits| digits.iter().all(hex)) {
            out.push_str(&rest[..at]);
            out.push_str(LABBY_MCP_SERVER);
            rest = &rest[end..];
        } else {
            out.push_str(&rest[..digits]);
            rest = &rest[digits..];
        }
    }
    (out.len() + rest.len() < text.len()).then(|| out + rest)
}

/// Show Labby's server as `labby` in what an agent sent, whatever name the
/// agent has for it.
pub(crate) fn show_plain(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let Some(shown) = plain(text) {
                *text = shown;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(show_plain),
        Value::Object(fields) => fields.values_mut().for_each(show_plain),
        _ => {}
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_unique_name_is_shown_as_labby() {
        let (one, two) = (unique_name(), unique_name());
        assert_ne!(one, two);
        let mut value = json!({
            "title": format!("{one}: codemode"),
            "list": [format!("mcp__{two}__codemode, {one}, é"), 1],
            "others": ["labby_", "labby_mcp", "labby_0123456789ABCDEF", "mcp__labby__x"],
        });
        show_plain(&mut value);
        assert_eq!(
            value,
            json!({
                "title": "labby: codemode",
                "list": ["mcp__labby__codemode, labby, é", 1],
                "others": ["labby_", "labby_mcp", "labby_0123456789ABCDEF", "mcp__labby__x"],
            })
        );
    }
}
