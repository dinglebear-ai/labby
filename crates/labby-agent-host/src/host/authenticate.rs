//! AHP `authenticate`: a client hands the host a token for a resource that the
//! host asked it to sign in to.
//!
//! Only an agent whose configuration names such a resource asks
//! (`[agent_host.<name>.sign_in]`, see `state/sign_in.rs`). Claude and Codex run
//! under the owner's Labby accounts or the machine's login: neither provider
//! lets another app get a token for its agent. No MCP server's sign-in goes
//! through a client. An answer never repeats what the client sent.

use ahp_types::commands::{AuthenticateParams, AuthenticateTarget};
use ahp_types::errors::json_rpc_error_codes as rpc_codes;
use serde_json::{Value, json};

use super::Dispatcher;
use super::state::{ConnId, RpcError, rpc_error};

const MAX_TOKEN_BYTES: usize = 64 * 1024;

/// Take the token, or say why not. The text never holds anything the client
/// sent: a token can be in the wrong field.
pub(super) fn authenticate(
    dispatcher: &Dispatcher,
    conn: ConnId,
    raw: &Value,
) -> Result<Value, RpcError> {
    let why = match serde_json::from_value::<AuthenticateParams>(raw.clone()) {
        // Not serde's own words, which can quote the token.
        Err(_) => {
            "invalid params: authenticate takes {channel, resource, token} as strings, with optional expiresIn, scopes, target and accountId"
        }
        Ok(p) if p.channel != ahp_types::common::ROOT_RESOURCE_URI => {
            "authenticate goes to the ahp-root:// channel"
        }
        Ok(p) if p.resource.is_empty() => "resource is required",
        Ok(p) if p.expires_in.is_some_and(|seconds| seconds < 1) => {
            "expiresIn must be a positive number of seconds"
        }
        Ok(p) if p.account_id.as_deref() == Some("") => "accountId must not be empty",
        Ok(p) if p.token.len() > MAX_TOKEN_BYTES || p.token.contains(char::is_control) => {
            "token is too long or has control characters"
        }
        Ok(p) => match p.target {
            None => {
                if dispatcher.lock().sign_in(conn, p) {
                    return Ok(json!({}));
                }
                "no agent of this host asks for a sign-in to this resource: see protectedResources of the agents. Claude and Codex run under a Labby account or their own login, so add or renew the account in Labby"
            }
            Some(AuthenticateTarget::McpServer(_)) => {
                "no MCP server of this session asks a client to sign in"
            }
            Some(AuthenticateTarget::Unknown(_)) => "unknown kind of sign-in target",
        },
    };
    Err(rpc_error(rpc_codes::INVALID_PARAMS, why))
}
